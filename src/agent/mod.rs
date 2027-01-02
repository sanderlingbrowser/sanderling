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
pub(crate) use pages::Clipboard;
mod requests;
pub(crate) use requests::Rules;
mod session;
pub(crate) use session::{fence, json_of, parse, without_unseen};
mod tools;
mod window;
pub(crate) use window::{AgentWindow, Shown};

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::error::Error;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use net::request_filter::{set_request_filter, set_watched_stages};
use sanderling::ad_block::AdBlocker;
use sanderling::ad_block::lists::{self, Folders};
use sanderling::proxy::{Proxies, Runner};
use serde_json::Value;
use servo::{
    EventLoopWaker, Opts, Preferences, RefreshDriver, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext,
};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoopProxy;

use self::mcp::{Content, Message};
use self::pages::Pages;
pub(crate) use self::requests::{Requests, STAGES as REQUEST_STAGES};
use self::session::{Session, Turn};
use self::tools::Call;
use crate::browser;
use crate::settings::Settings;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 900;
/// The time from one picture to the next, and how short it can be while an agent waits.
const FRAME: Duration = Duration::from_micros(16_667);
const FAST_FRAME: Duration = Duration::from_millis(2);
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
    // The program inside an AppImage is gone when it ends.
    let program = sanderling_updater::whole::appimage(&program).unwrap_or(program);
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
    let mut output = take_output()?;
    let input = Arc::new(Input::default());
    let front = Front::open(options.show, options.left_monitor)?;
    if options.job == Job::Serve {
        listen(input.clone(), front.waker(), output.try_clone()?)?;
        // The listener handles initialization, discovery and pings without Servo.
        // Wait only in windowless MCP mode. A visible window needs its event loop.
        if let Front::Hidden(signal) = &front
            && std::env::var_os("SANDERLING_DEFER_MCP_START").as_deref() == Some(std::ffi::OsStr::new("1"))
            && !input.wait_for_call(signal)
        {
            return Ok(());
        }
    }
    let start = Start {
        front,
        allow_ads: options.allow_ads,
        rules: Rules::default(),
        skips_animations: true,
        ignores_certificates: false,
        // Going back loads the page again, mostly from the cache.
        kept_pages: 0,
    };
    let machine = start.run()?;
    // It can only be deleted once nothing below uses the engine any more, which saves on its end.
    let _profile = machine.profile.clone();
    let pages = Pages::new(
        machine.servo.clone(),
        machine.context.clone(),
        machine.requests.clone(),
        machine.scale,
    );
    let engine = Engine {
        machine,
        pages: pages.clone(),
        input: input.clone(),
        current: RefCell::default(),
        is_stopped: Cell::default(),
    };
    let machine = &engine.machine;
    let session = Session::new(
        pages.clone(),
        machine.requests.clone(),
        machine.context.clone(),
        &engine,
    );
    let result = match options.job {
        Job::Serve => serve(&engine, session, &input, &mut output),
        Job::Read(address) => print(session, &address, &mut output),
    };
    pages.close_all();
    engine.machine.proxy_script.take();
    result
}

/// How to start the engine for a program that drives it.
pub(crate) struct Start {
    pub front: Front,
    pub allow_ads: bool,
    pub rules: Rules,
    /// Whether what fades in is there at once.
    pub skips_animations: bool,
    pub ignores_certificates: bool,
    /// How many earlier pages of a tab stay in memory.
    pub kept_pages: i64,
}

impl Start {
    /// Starts the engine with a profile of its own.
    pub fn run(self) -> Result<Machine, Box<dyn Error>> {
        crate::updates::hold_place();
        let front = self.front;
        let waker = front.waker();
        let is_working = Arc::new(AtomicBool::new(false));
        let (context, scale): (Rc<dyn RenderingContext>, f64) = match &front {
            Front::Window(window) => (window.context.clone(), window.window.scale_factor()),
            Front::Hidden(_) => {
                let size = PhysicalSize::new(WIDTH, HEIGHT);
                let pace = Rc::new(Pace::new(is_working.clone())?);
                let context = SoftwareRenderingContext::new_with_refresh_driver(size, pace)
                    .map_err(|error| format!("could not set up drawing: {error:?}"))?;
                (Rc::new(context), 1.0)
            }
        };

        // The newest lists of the person's browser, which this only reads.
        let data = browser::data_folder().ok();
        let blocker = Arc::new(AdBlocker::default());
        blocker.choose(!self.allow_ads, []);
        lists::load(&blocker, &Folders::new(data.as_deref()));
        blocker.set_waker(waker.clone_box());
        servo::page_filter::set(Some(blocker.clone()));
        let preferences = sanderling::engine::preferences(cfg!(feature = "webgl"));
        let requests = Arc::new(Requests::new(blocker, self.rules));
        // Without the system's proxy there may be no way to the internet.
        let settings = data.as_deref().and_then(Settings::load);
        let settings = settings.unwrap_or_default();
        let follows_system = settings.system_proxy.unwrap_or(true);
        let filter = requests.clone();
        let proxies = browser::proxies(&preferences, follows_system, move |host| {
            filter.choose_host(host);
        });
        proxies.set_waker(waker.clone_box());
        proxies.use_for_all();
        set_request_filter(Some(requests.clone()));
        set_watched_stages(requests::STAGES);

        servo::IS_AUTOMATED.store(true, Ordering::Relaxed);
        servo::SKIPS_ANIMATIONS.store(self.skips_animations, Ordering::Relaxed);
        let profile = Profile::new()?;
        let servo = ServoBuilder::default()
            .opts(Opts {
                config_dir: Some(profile.0.clone()),
                multiprocess: browser::has_sandbox(),
                hard_fail: false,
                ignore_certificate_errors: self.ignores_certificates,
                ..Opts::default()
            })
            .preferences(Preferences {
                session_history_max_length: self.kept_pages,
                dom_webgpu_enabled: sanderling::engine::has_webgpu(settings.webgpu),
                ..preferences
            })
            .event_loop_waker(waker.clone_box())
            .build();
        servo.turn_privacy_control(settings.privacy_control.unwrap_or(true));
        proxies.set_downloader(servo.network_manager().downloader());
        // Otherwise what goes wrong in pages fills the agent's own log.
        if std::env::var_os("RUST_LOG").is_some() {
            servo.setup_logging();
        }
        let runner = Runner::new(&servo, context.clone());
        Ok(Machine {
            proxies,
            proxy_script: RefCell::new(Some(runner)),
            servo,
            front,
            context,
            scale: scale as f32,
            requests,
            is_working,
            profile: Rc::new(profile),
        })
    }
}

/// The engine, and what makes it go on.
pub(crate) struct Machine {
    proxies: Proxies,
    /// None once the engine ends.
    pub proxy_script: RefCell<Option<Runner>>,
    pub servo: Servo,
    pub front: Front,
    pub context: Rc<dyn RenderingContext>,
    pub scale: f32,
    pub requests: Arc<Requests>,
    /// Whether someone waits for an answer.
    pub is_working: Arc<AtomicBool>,
    /// The last, as it can only be deleted once nothing uses it.
    profile: Rc<Profile>,
}

impl Machine {
    /// Waits for something to happen, but not longer than `limit`, and does it. Returns whether the
    /// person has closed the window.
    pub fn turn(&self, limit: Duration, pages: &impl Shown) -> bool {
        let is_closed = match &self.front {
            Front::Hidden(signal) => {
                signal.wait(limit);
                false
            }
            Front::Window(window) => window.turn(limit, pages),
        };
        self.servo.spin_event_loop();
        if let Some(runner) = &mut *self.proxy_script.borrow_mut() {
            runner.tick(&self.proxies);
        }
        is_closed
    }

    /// Clicks go to what has been drawn, and animations go on only when they are.
    pub fn draw(&self, pages: &impl Shown) {
        match &self.front {
            Front::Window(window) => window.draw(pages),
            Front::Hidden(_) => {
                if pages.is_frame_ready().take()
                    && let Some(page) = pages.page()
                {
                    page.paint();
                }
            }
        }
    }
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
        engine.machine.is_working.store(true, Ordering::Relaxed);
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
        engine.machine.is_working.store(false, Ordering::Relaxed);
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

/// The engine as the agent uses it.
struct Engine {
    machine: Machine,
    pages: Rc<Pages>,
    input: Arc<Input>,
    /// The request that is being worked on.
    current: RefCell<Option<Value>>,
    /// Whether the person has closed the window.
    is_stopped: Cell<bool>,
}

pub(crate) enum Front {
    /// Nothing is shown.
    Hidden(Arc<Signal>),
    Window(AgentWindow),
}

impl Front {
    pub fn open(show: bool, left_monitor: bool) -> Result<Self, Box<dyn Error>> {
        #[cfg(target_os = "linux")]
        if !has_egl() {
            return Err("libEGL.so.1 is missing, which Sanderling draws with. It comes with Mesa: \
                        `libegl1` and `libgl1-mesa-dri` on Debian and Ubuntu, `mesa-libEGL` and \
                        `mesa-dri-drivers` on Fedora"
                .into());
        }
        if !show {
            return Ok(Self::Hidden(Arc::default()));
        }
        let size = (f64::from(WIDTH), f64::from(HEIGHT));
        Ok(Self::Window(AgentWindow::open(size, left_monitor)?))
    }

    pub fn waker(&self) -> Waker {
        match self {
            Self::Hidden(signal) => Waker::Signal(signal.clone()),
            Self::Window(window) => Waker::Window(Arc::new(Mutex::new(window.waker()))),
        }
    }
}

impl Turn for Engine {
    fn turn(&self, limit: Duration) -> Result<(), String> {
        if self.machine.turn(limit, &*self.pages) {
            self.is_stopped.set(true);
        }
        self.pages.clean_up();
        self.machine.draw(&*self.pages);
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

/// What the agent has sent.
#[derive(Default)]
struct Input(Mutex<Incoming>);

impl Input {
    /// Leave the first call queued for serve(). The signal remembers a wake
    /// between checking the queue and sleeping. A cancellation can empty it.
    fn wait_for_call(&self, signal: &Signal) -> bool {
        loop {
            {
                let incoming = lock(&self.0);
                if !incoming.calls.is_empty() {
                    return true;
                }
                if incoming.is_closed {
                    return false;
                }
            }
            signal.wait(Duration::from_secs(60));
        }
    }
}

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

/// Says when the next picture is drawn, without a window. Nobody watches, so they come as fast as
/// they are needed while an agent waits, and at the usual pace for the rest of the time.
struct Pace(mpsc::Sender<Box<dyn Fn() + Send>>);

impl Pace {
    fn new(is_working: Arc<AtomicBool>) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Box<dyn Fn() + Send>>();
        std::thread::Builder::new().name("Pace".into()).spawn(move || {
            while let Ok(first) = receiver.recv() {
                let is_fast = is_working.load(Ordering::Relaxed);
                std::thread::sleep(if is_fast { FAST_FRAME } else { FRAME });
                first();
                receiver.try_iter().for_each(|start| start());
            }
        })?;
        Ok(Self(sender))
    }
}

impl RefreshDriver for Pace {
    fn observe_next_frame(&self, start: Box<dyn Fn() + Send + 'static>) {
        // The thread ends only when this does.
        let _ = self.0.send(start);
    }
}

/// Wakes the main thread when there is no window.
#[derive(Default)]
pub(crate) struct Signal {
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
pub(crate) enum Waker {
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
pub(crate) fn take_output() -> std::io::Result<File> {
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

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
