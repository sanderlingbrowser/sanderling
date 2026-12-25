//! Lets an AI agent use the browser: `sanderling --mcp`, or `sanderling --read ADDRESS` for one page.
//!
//! The agent starts a process of its own and talks to it over standard input and output. There is
//! no port that something else could connect to, such as a page or another program. The process
//! has its own profile, which is deleted when it ends, and knows nothing of the person's: not
//! their cookies, history, extensions or clipboard.
//!
//! - `mcp.rs` speaks the protocol, and `tools.rs` has what can be asked for.
//! - `session.rs` does it, with the tabs in `pages.rs` and the script `page.js` in each page.
//! - `requests.rs` keeps pages out of the local network, and knows when they are done.
//! - `window.rs` is for watching.

mod mcp;
mod pages;
mod requests;
mod session;
mod tools;
mod window;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::error::Error;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use net::request_filter::{set_request_filter, set_watched_stages};
use sanderling::ad_block::AdBlocker;
use sanderling::ad_block::lists::{self, Folders};
use serde_json::Value;
use servo::{
    EventLoopWaker, Opts, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext,
};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoopProxy;

use self::mcp::{Content, Message};
use self::pages::Pages;
use self::requests::Requests;
use self::session::{Session, Turn};
use self::tools::Call;
use self::window::AgentWindow;
use crate::browser;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 900;
/// The start of the names of the folders for profiles.
const PROFILE: &str = "sanderling-agent-";
/// Folders this old are of browsers that were ended before they could clean up.
const ABANDONED_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);

pub struct Options {
    pub job: Job,
    /// Show a window with what the agent does.
    pub show: bool,
    pub left_monitor: bool,
    pub allow_ads: bool,
}

#[derive(Clone, PartialEq)]
pub enum Job {
    /// Do what an agent says, until it goes away.
    Serve,
    /// Print the text of one page.
    Read(String),
}

/// How to tell an agent about this, for `--mcp-setup`.
pub fn setup() -> String {
    let program = std::env::current_exe().unwrap_or_else(|_| "sanderling".into());
    let program = program.display().to_string();
    let settings = serde_json::json!({
        "mcpServers": { "sanderling": { "command": program, "args": ["--mcp"] } }
    });
    format!(
        "Claude Code:\n\n    claude mcp add sanderling -- \"{program}\" --mcp\n\n\
         Codex:\n\n    codex mcp add sanderling -- \"{program}\" --mcp\n\n\
         Claude Desktop, Cursor and most others, in their settings for MCP servers:\n\n{settings:#}\n\n\
         Add \"--show\" after \"--mcp\" to watch the agent in a window.\n"
    )
}

pub fn run(options: Options) -> Result<(), Box<dyn Error>> {
    #[cfg(target_os = "linux")]
    if !has_egl() {
        return Err("libEGL.so.1 is missing, which Sanderling draws with. It comes with Mesa: \
                    `libegl1` and `libgl1-mesa-dri` on Debian and Ubuntu, `mesa-libEGL` and \
                    `mesa-dri-drivers` on Fedora"
            .into());
    }
    let mut output = take_output()?;
    let input = Arc::new(Input::default());
    let front = if options.show {
        let size = (f64::from(WIDTH), f64::from(HEIGHT));
        Front::Window(AgentWindow::open(size, options.left_monitor)?)
    } else {
        Front::Hidden(Arc::default())
    };
    let waker = match &front {
        Front::Hidden(signal) => Waker::Signal(signal.clone()),
        Front::Window(window) => Waker::Window(Arc::new(Mutex::new(window.waker()))),
    };
    if options.job == Job::Serve {
        listen(input.clone(), waker.clone(), output.try_clone()?)?;
    }
    let (context, scale): (Rc<dyn RenderingContext>, f64) = match &front {
        Front::Window(window) => (window.context.clone(), window.window.scale_factor()),
        Front::Hidden(_) => {
            let context = SoftwareRenderingContext::new(PhysicalSize::new(WIDTH, HEIGHT))
                .map_err(|error| format!("could not set up drawing: {error:?}"))?;
            (Rc::new(context), 1.0)
        }
    };

    // The newest lists of the person's browser, which this only reads.
    let data = browser::data_folder().ok();
    let blocker = Arc::new(AdBlocker::default());
    blocker.choose(!options.allow_ads, []);
    lists::load(&blocker, &Folders::new(data.as_deref()));
    blocker.set_waker(waker.clone_box());
    servo::page_filter::set(Some(blocker.clone()));
    let preferences = browser::preferences(cfg!(feature = "webgl"));
    let requests = Arc::new(Requests::new(
        blocker,
        &[
            &preferences.network_http_proxy_uri,
            &preferences.network_https_proxy_uri,
        ],
    ));
    set_request_filter(Some(requests.clone()));
    set_watched_stages(requests::STAGES);

    servo::IS_AUTOMATED.store(true, Ordering::Relaxed);
    let profile = Profile::new()?;
    let servo = ServoBuilder::default()
        .opts(Opts {
            config_dir: Some(profile.0.clone()),
            multiprocess: browser::has_sandbox(),
            hard_fail: false,
            ..Opts::default()
        })
        .preferences(Preferences {
            // Going back loads the page again, mostly from the cache.
            session_history_max_length: 0,
            ..preferences
        })
        .event_loop_waker(waker.clone_box())
        .build();
    // Otherwise what goes wrong in pages fills the agent's own log.
    if std::env::var_os("RUST_LOG").is_some() {
        servo.setup_logging();
    }
    let pages = Pages::new(
        servo.clone(),
        context.clone(),
        requests.clone(),
        scale as f32,
    );
    let engine = Engine {
        servo,
        front,
        pages: pages.clone(),
        input: input.clone(),
        current: RefCell::default(),
        is_stopped: Cell::default(),
    };
    let session = Session::new(pages.clone(), requests, context, &engine, random_mark()?);
    let result = match options.job {
        Job::Serve => serve(&engine, session, &input, &mut output),
        Job::Read(address) => print(session, &address, &mut output),
    };
    pages.close_all();
    result
}

/// Servers and containers, where agents often run, may not have it.
#[cfg(target_os = "linux")]
fn has_egl() -> bool {
    // SAFETY: loading this library has no effect but that it is there, which the engine does next.
    !unsafe { libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY) }.is_null()
}

/// Does what the agent asks for until it closes standard input, or the person the window.
fn serve(
    engine: &Engine,
    mut session: Session,
    input: &Input,
    output: &mut File,
) -> Result<(), Box<dyn Error>> {
    loop {
        let next = lock(&input.0).calls.pop_front();
        let Some(call) = next else {
            if engine.turn(Duration::from_secs(1)).is_err() {
                return Ok(());
            }
            continue;
        };
        engine.current.replace(Some(call.id.clone()));
        let result = Call::parse(&call.name, call.arguments).and_then(|call| session.call(call));
        engine.current.take();
        // An answer to what was cancelled is not allowed.
        let is_cancelled = lock(&input.0).take_cancelled(&call.id);
        if !is_cancelled {
            let answer = mcp::answer(call.id, call.is_modern, result);
            if mcp::write(output, &answer).is_err() {
                return Ok(());
            }
        }
        if engine.is_stopped.get() {
            return Ok(());
        }
    }
}

fn print(mut session: Session, address: &str, output: &mut File) -> Result<(), Box<dyn Error>> {
    let mut show = |call| -> Result<(), Box<dyn Error>> {
        for content in session.call(call)? {
            if let Content::Text(text) = content {
                writeln!(output, "{text}")?;
            }
        }
        Ok(())
    };
    show(Call::Open(tools::Open {
        url: address.to_owned(),
        new_tab: false,
    }))
}

/// The engine, and what makes it go on.
struct Engine {
    servo: Servo,
    front: Front,
    pages: Rc<Pages>,
    input: Arc<Input>,
    /// The request that is being worked on.
    current: RefCell<Option<Value>>,
    /// Whether the person has closed the window.
    is_stopped: Cell<bool>,
}

enum Front {
    /// Nothing is shown.
    Hidden(Arc<Signal>),
    Window(AgentWindow),
}

impl Turn for Engine {
    fn turn(&self, limit: Duration) -> Result<(), String> {
        match &self.front {
            Front::Hidden(signal) => signal.wait(limit),
            Front::Window(window) => {
                if window.turn(limit, &self.pages) {
                    self.is_stopped.set(true);
                }
            }
        }
        self.servo.spin_event_loop();
        self.pages.clean_up();
        match &self.front {
            Front::Hidden(_) => self.draw(),
            Front::Window(window) => window.draw(&self.pages),
        }
        if self.is_stopped.get() {
            return Err("The person closed the browser window to stop this. Do not go on without asking them.".into());
        }
        let input = lock(&self.input.0);
        if input.is_closed {
            return Err("The agent is gone.".into());
        }
        let current = self.current.borrow();
        if current.as_ref().is_some_and(|id| input.cancelled.contains(id)) {
            return Err("Cancelled.".into());
        }
        Ok(())
    }
}

impl Engine {
    /// Clicks go to what has been drawn, and animations go on only when they are.
    fn draw(&self) {
        if self.pages.is_frame_ready.take()
            && let Some(page) = self.pages.page()
        {
            page.paint();
        }
    }
}

/// What the agent has sent.
#[derive(Default)]
struct Input(Mutex<Incoming>);

#[derive(Default)]
struct Incoming {
    calls: VecDeque<Waiting>,
    cancelled: Vec<Value>,
    is_closed: bool,
}

struct Waiting {
    id: Value,
    name: String,
    arguments: Value,
    is_modern: bool,
}

impl Incoming {
    fn take_cancelled(&mut self, id: &Value) -> bool {
        let position = self.cancelled.iter().position(|cancelled| cancelled == id);
        position.map(|position| self.cancelled.remove(position)).is_some()
    }
}

/// Reads standard input on a thread of its own, so that cancelling works while something runs.
fn listen(input: Arc<Input>, waker: Waker, mut output: File) -> std::io::Result<()> {
    let listen = move || {
        let mut lines = BufReader::new(std::io::stdin());
        while let Some(line) = mcp::read_line(&mut lines) {
            let message = mcp::take(&line, &mut |reply| {
                // If this fails, standard input ends too.
                let _ = mcp::write(&mut output, &reply);
            });
            let mut incoming = lock(&input.0);
            match message {
                Some(Message::Call { id, name, arguments, is_modern }) => {
                    incoming.calls.push_back(Waiting { id, name, arguments, is_modern });
                }
                Some(Message::Cancel(id)) => {
                    // Only for what is still to be answered, so that they do not pile up.
                    let count = incoming.calls.len();
                    incoming.calls.retain(|call| call.id != id);
                    if incoming.calls.len() == count && incoming.cancelled.len() < 100 {
                        incoming.cancelled.push(id);
                    }
                }
                None => continue,
            }
            drop(incoming);
            waker.wake();
        }
        lock(&input.0).is_closed = true;
        waker.wake();
    };
    std::thread::Builder::new().name("Agent".into()).spawn(listen)?;
    Ok(())
}

/// Wakes the main thread when there is no window.
#[derive(Default)]
struct Signal {
    is_set: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    fn wait(&self, limit: Duration) {
        let is_set = lock(&self.is_set);
        let result = self.changed.wait_timeout_while(is_set, limit, |is_set| !*is_set);
        *result.unwrap_or_else(PoisonError::into_inner).0 = false;
    }

    fn set(&self) {
        *lock(&self.is_set) = true;
        self.changed.notify_one();
    }
}

#[derive(Clone)]
enum Waker {
    Signal(Arc<Signal>),
    Window(Arc<Mutex<EventLoopProxy<()>>>),
}

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        match self {
            Self::Signal(signal) => signal.set(),
            Self::Window(proxy) => {
                // This fails only once the window is gone.
                let _ = lock(proxy).send_event(());
            }
        }
    }
}

/// A folder for cookies and what sites store, which goes when the agent does.
struct Profile(PathBuf);

impl Profile {
    fn new() -> Result<Self, Box<dyn Error>> {
        let folder = std::env::temp_dir();
        remove_abandoned(&folder);
        let folder = folder.join(format!("{PROFILE}{}", random_mark()?));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        // Fails if there is one already, which someone else could have put there.
        (builder.create(&folder))
            .map_err(|error| format!("could not make {}: {error}", folder.display()))?;
        Ok(Self(folder))
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        // What is still in use stays until `remove_abandoned`.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn remove_abandoned(folder: &Path) {
    let entries = folder.read_dir().into_iter().flatten().flatten();
    for entry in entries {
        let is_profile = entry.file_name().to_string_lossy().starts_with(PROFILE);
        let is_old = || {
            let changed = entry.metadata().ok()?.modified().ok()?;
            let age = SystemTime::now().duration_since(changed).ok()?;
            Some(age > ABANDONED_AFTER)
        };
        if is_profile && is_old() == Some(true) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn random_mark() -> Result<String, Box<dyn Error>> {
    let mut bytes = [0; 6];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random numbers: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Takes standard output for the agent alone. What else is printed there, by the engine or a
/// driver, goes to standard error, as it would break the protocol.
fn take_output() -> std::io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        let output = std::io::stdout().as_fd().try_clone_to_owned()?;
        // SAFETY: both are open as long as the process runs.
        if unsafe { libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(File::from(output))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        };
        let output = std::io::stdout().as_handle().try_clone_to_owned()?;
        // SAFETY: this changes only which handle is used from now on.
        unsafe { SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE)) };
        Ok(File::from(output))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
