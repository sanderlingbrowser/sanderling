//! Private windows. All of them are in a process of their own, which gets no folder to keep
//! anything in: cookies, what sites store and downloaded pages are only in its memory, and end with
//! it when the last private window closes.
//!
//! The browser that starts it and the private one talk over the standard input and output, in lines:
//!
//! - to the private one: the address for another private window, or an empty line for an empty tab.
//!   It answers each with `OPENED`.
//! - from the private one: `WINDOW` and an address or nothing, for a normal window.

use std::collections::VecDeque;
use std::error::Error;
use std::io::{BufRead, BufReader, Write, stdin, stdout};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
#[cfg(target_os = "macos")]
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
#[cfg(target_os = "macos")]
use std::time::Duration;

pub use sanderling::is_private;
use url::Url;

use crate::browser::Request;
use crate::updates;

/// The option for a private window.
pub const OPTION: &str = "--private";
/// The option that says that the browser has started it, and talks to it.
pub const TALK_OPTION: &str = "--from-browser";

const OPENED: &str = "opened";
const WINDOW: &str = "window ";
const FRONT: &str = "front";
const SCRIPT_REQUEST: &str = "script-request";
#[cfg(target_os = "macos")]
const SCRIPT_STATE: &str = "script-state";
#[cfg(target_os = "macos")]
const SCRIPT_STATE_PREFIX: &str = "script-state ";

static IS_TALKING: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
static SCRIPT_REPLY: OnceLock<(Mutex<Option<String>>, Condvar)> = OnceLock::new();

/// Makes this process a private one. Call this before anything else has started. Returns what the
/// first window is to open, if a browser says so.
pub fn begin(is_from_browser: bool) -> Option<Url> {
    sanderling::make_private();
    IS_TALKING.store(is_from_browser, Ordering::Relaxed);
    if !is_from_browser {
        return None;
    }
    let mut line = String::new();
    // Without a line, the window has an empty tab.
    let _ = stdin().lock().read_line(&mut line);
    Url::parse(line.trim_end()).ok()
}

/// Whether another browser has started this private one, and says what it is to open.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn is_from_browser() -> bool {
    IS_TALKING.load(Ordering::Relaxed)
}

/// In the private process: passes on what the browser asks for.
pub fn listen(requests: Sender<Request>, wake: impl Fn() + Send + 'static) {
    if !IS_TALKING.load(Ordering::Relaxed) {
        return;
    }
    let listening = thread::Builder::new()
        .name("Private windows".into())
        .spawn(move || {
            // Ends when the browser does. The private windows stay.
            for line in stdin().lock().lines().map_while(Result::ok) {
                #[cfg(target_os = "macos")]
                if receive_script_state(&line) {
                    continue;
                }
                let request = Request::Window {
                    url: Url::parse(&line).ok(),
                    is_asked: true,
                };
                if requests.send(request).is_err() {
                    return;
                }
                wake();
            }
        });
    if let Err(error) = listening {
        eprintln!("sanderling: the browser cannot open more private windows: {error}");
    }
}

/// In the private process: tells the browser that a window is open.
pub fn answer() {
    say(OPENED);
}

/// In the private process: tells the browser that a private window came to the front.
#[cfg(target_os = "macos")]
pub fn tell_front() {
    say(FRONT);
}

#[cfg(target_os = "macos")]
fn script_reply() -> &'static (Mutex<Option<String>>, Condvar) {
    SCRIPT_REPLY.get_or_init(|| (Mutex::new(None), Condvar::new()))
}

/// In the private process: takes what the browser sent for a scripting request.
#[cfg(target_os = "macos")]
fn receive_script_state(line: &str) -> bool {
    let state = if line == SCRIPT_STATE {
        Some(String::new())
    } else {
        line.strip_prefix(SCRIPT_STATE_PREFIX).map(str::to_owned)
    };
    let Some(state) = state else {
        return false;
    };
    let (lock, wake) = script_reply();
    *lock.lock().unwrap_or_else(|error| error.into_inner()) = Some(state);
    wake.notify_all();
    true
}

/// In the private process: asks the browser for the windows that AppleScript may see.
/// None if no answer comes, and an empty string if it may see none.
#[cfg(target_os = "macos")]
pub fn ask_script() -> Option<String> {
    let (lock, wake) = script_reply();
    let mut slot = lock.lock().unwrap_or_else(|error| error.into_inner());
    *slot = None;
    if !say(SCRIPT_REQUEST) {
        return None;
    }
    let (mut slot, timeout) = wake
        .wait_timeout_while(slot, Duration::from_secs(5), |slot| slot.is_none())
        .unwrap_or_else(|error| error.into_inner());
    if timeout.timed_out() {
        return None;
    }
    slot.take()
}

/// In the private process: opens a normal window, in the browser that runs already if there is one.
pub fn open_normal(url: Option<&Url>) {
    let address = url.map_or("", Url::as_str);
    if say(&format!("{WINDOW}{address}")) {
        return;
    }
    // An update may have come since this process started.
    let launcher = updates::launcher().map_or_else(std::env::current_exe, Ok);
    let started = launcher.and_then(|program| {
        Command::new(program)
            .args(url.map(Url::as_str))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
    });
    if let Err(error) = started {
        eprintln!("sanderling: could not open a window: {error}");
    }
}

fn say(line: &str) -> bool {
    IS_TALKING.load(Ordering::Relaxed) && {
        let mut output = stdout().lock();
        writeln!(output, "{line}")
            .and_then(|()| output.flush())
            .is_ok()
    }
}

/// In the browser: its private windows.
pub struct PrivateWindows {
    /// What the private process gets besides `OPTION`.
    options: Vec<&'static str>,
    requests: Sender<Request>,
    wake: Box<dyn Fn() -> Box<dyn Fn() + Send>>,
    /// Counts the processes.
    number: u64,
    running: Option<Running>,
}

struct Running {
    input: ChildStdin,
    /// What it has not opened yet. It may be about to end.
    waiting: VecDeque<Option<Url>>,
    has_answered: bool,
}

impl PrivateWindows {
    /// `wake` makes a function that has the browser look at `requests`.
    pub fn new(
        options: Vec<&'static str>,
        requests: Sender<Request>,
        wake: impl Fn() -> Box<dyn Fn() + Send> + 'static,
    ) -> Self {
        Self {
            options,
            requests,
            wake: Box::new(wake),
            number: 0,
            running: None,
        }
    }

    /// Whether this is the process that is running.
    pub fn is_current(&self, number: u64) -> bool {
        self.number == number
    }

    /// Opens a private window. None is an empty tab.
    pub fn open(&mut self, url: Option<Url>) {
        if let Some(running) = &mut self.running
            && running.ask(url.clone())
        {
            return;
        }
        if let Err(error) = self.start(url) {
            eprintln!("sanderling: could not open a private window: {error}");
        }
    }

    fn start(&mut self, url: Option<Url>) -> Result<(), Box<dyn Error>> {
        let mut process = Command::new(std::env::current_exe()?)
            // The driver of the graphics card would keep what it has made for pages with WebGL.
            .env("MESA_SHADER_CACHE_DISABLE", "true")
            .env("__GL_SHADER_DISK_CACHE", "0")
            .args([OPTION, TALK_OPTION])
            .args(&self.options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        #[cfg(windows)]
        let_come_to_front(process.id());
        let input = process.stdin.take().ok_or("it has no input")?;
        let mut running = Running {
            input,
            waiting: VecDeque::new(),
            has_answered: false,
        };
        running.ask(url);
        self.number += 1;
        self.running = Some(running);
        let (number, requests, wake) = (self.number, self.requests.clone(), (self.wake)());
        thread::Builder::new()
            .name("Private windows".into())
            .spawn(move || follow(process, number, &requests, &*wake))?;
        Ok(())
    }

    /// Sends the windows that AppleScript may see to the private process.
    #[cfg(target_os = "macos")]
    pub fn answer_script(&mut self, number: u64, snapshot: Option<&str>) {
        let Some(running) = self.running.as_mut().filter(|_| number == self.number) else {
            return;
        };
        let result = match snapshot {
            Some(snapshot) => writeln!(running.input, "{SCRIPT_STATE_PREFIX}{snapshot}"),
            None => writeln!(running.input, "{SCRIPT_STATE}"),
        };
        if result.is_ok() {
            let _ = running.input.flush();
        }
    }

    /// The private process has opened what it was asked for first.
    pub fn opened(&mut self, number: u64) {
        if let Some(running) = self.running.as_mut().filter(|_| number == self.number) {
            running.waiting.pop_front();
            running.has_answered = true;
        }
    }

    /// The private process has ended. What came too late for it opens in a new one.
    /// Returns whether this was the running process.
    pub fn ended(&mut self, number: u64) -> bool {
        let Some(ended) = self.running.take_if(|_| number == self.number) else {
            return false;
        };
        if !ended.has_answered {
            // Another one would fail too.
            eprintln!("sanderling: could not open a private window");
            return true;
        }
        for url in ended.waiting {
            self.open(url);
        }
        true
    }
}

impl Running {
    /// Returns whether it may have heard.
    fn ask(&mut self, url: Option<Url>) -> bool {
        let address = url.as_ref().map_or("", Url::as_str);
        let has_written = writeln!(self.input, "{address}").is_ok();
        if has_written {
            self.waiting.push_back(url);
        }
        has_written
    }
}

#[derive(Debug, PartialEq)]
enum Line {
    Opened,
    Window(Option<Url>),
    Front,
    ScriptRequest,
    Ignore,
}

fn parse_line(line: &str) -> Line {
    if line == OPENED {
        Line::Opened
    } else if let Some(address) = line.strip_prefix(WINDOW) {
        Line::Window(Url::parse(address).ok())
    } else if line == FRONT {
        Line::Front
    } else if line == SCRIPT_REQUEST {
        Line::ScriptRequest
    } else {
        Line::Ignore
    }
}

/// Passes on what a private process says, until it ends.
fn follow(mut process: Child, number: u64, requests: &Sender<Request>, wake: &dyn Fn()) {
    let output = process.stdout.take().into_iter();
    for line in output.flat_map(|output| BufReader::new(output).lines().map_while(Result::ok)) {
        let request = match parse_line(&line) {
            Line::Opened => Request::PrivateOpened(number),
            Line::Window(url) => Request::Window {
                url,
                is_asked: false,
            },
            Line::Front => {
                #[cfg(target_os = "macos")]
                {
                    if requests.send(Request::PrivateFront(number)).is_err() {
                        return;
                    }
                    wake();
                }
                continue;
            }
            Line::ScriptRequest => {
                #[cfg(target_os = "macos")]
                {
                    if requests.send(Request::PrivateScript(number)).is_err() {
                        return;
                    }
                    wake();
                }
                continue;
            }
            Line::Ignore => continue,
        };
        if requests.send(request).is_err() {
            return;
        }
        wake();
    }
    let _ = process.wait();
    let _ = requests.send(Request::PrivateEnded(number));
    wake();
}

/// Windows lets only the program in front put another one there.
#[cfg(windows)]
fn let_come_to_front(process: u32) {
    // SAFETY: this takes no pointers. If it fails, the window opens behind this one.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(process) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_parse_into_what_the_private_process_says() {
        assert_eq!(parse_line("opened"), Line::Opened);
        assert_eq!(
            parse_line("window https://example.com/"),
            Line::Window(Some(Url::parse("https://example.com/").unwrap()))
        );
        assert_eq!(parse_line("window "), Line::Window(None));
        assert_eq!(parse_line("front"), Line::Front);
        assert_eq!(parse_line("script-request"), Line::ScriptRequest);
        assert_eq!(parse_line("other"), Line::Ignore);
    }

    #[test]
    fn private_windows_know_the_current_process() {
        let (sender, _receiver) = std::sync::mpsc::channel();
        let mut windows = PrivateWindows::new(Vec::new(), sender, || Box::new(|| {}));
        windows.number = 3;
        assert!(windows.is_current(3));
        assert!(!windows.is_current(2));
    }
}
