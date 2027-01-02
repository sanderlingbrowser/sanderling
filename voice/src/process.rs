//! Starts the process that speaks, in the sandbox of each system.

use std::{env, io, thread};

use ipc_channel::ipc::{self, IpcReceiver, IpcSender};

use crate::speaker::{self, Job};

/// The first argument of the process that speaks. The second one is for [`run`].
pub const PROCESS: &str = "--voice-process";

/// More of them make it hardly faster, and pages need some too.
const MOST_THREADS: usize = 2;

/// The jobs of the process end when this is dropped, and with them the process.
pub(crate) struct Speaker {
    jobs: IpcSender<Job>,
    _process: Process,
}

impl Speaker {
    /// False if the process is gone.
    pub(crate) fn send(&self, job: Job) -> bool {
        self.jobs.send(job).is_ok()
    }
}

fn environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let threads = thread::available_parallelism().map_or(1, |count| count.get() / 2);
    ["RUST_BACKTRACE", "RUST_LOG", "LD_LIBRARY_PATH", "LD_PRELOAD"]
        .into_iter()
        .filter_map(|name| Some((name.into(), env::var_os(name)?)))
        // The name is that of a library which the voice does not use, but it looks there too.
        .chain([("RAYON_NUM_THREADS".into(), threads.clamp(1, MOST_THREADS).to_string().into())])
        .collect()
}

#[cfg(windows)]
type Process = sanderling_sandbox::Child;

#[cfg(windows)]
pub(crate) fn start() -> io::Result<Speaker> {
    let (link, jobs) = ipc::link_to_content_process::<Job>()?;
    let end = link.content_end();
    let process = sanderling_sandbox::spawn(
        &env::current_exe()?,
        &[PROCESS, &(end as usize).to_string()],
        &environment(),
        &[end],
        sanderling_sandbox::error_output(),
        sanderling_sandbox::Policy::default(),
        |process| link.serve(process.try_clone()?),
    )?;
    Ok(Speaker { jobs, _process: process })
}

#[cfg(target_os = "macos")]
type Process = sanderling_sandbox::Child;

#[cfg(target_os = "linux")]
struct Process(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "macos")]
fn spawn(token: &str) -> io::Result<Process> {
    sanderling_sandbox::spawn(
        &env::current_exe()?,
        &[PROCESS, token],
        &environment(),
        sanderling_sandbox::error_output(),
    )
}

#[cfg(target_os = "linux")]
fn spawn(token: &str) -> io::Result<Process> {
    use std::process::{Command, Stdio};

    let errors = sanderling_sandbox::error_output()
        .and_then(|errors| errors.try_clone_to_owned().ok())
        .map_or_else(Stdio::null, Into::into);
    // An update can have replaced the file. This is still the program that runs.
    Command::new("/proc/self/exe")
        .args([PROCESS, token])
        .env_clear()
        .envs(environment())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors)
        .spawn()
        .map(Process)
}

/// What the process says first: how to reach it, or why it could not lock itself in.
#[cfg(unix)]
type Hello = Result<IpcSender<Job>, String>;

#[cfg(unix)]
pub(crate) fn start() -> io::Result<Speaker> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use ipc::IpcOneShotServer;

    // What the process sends is checked. On macOS it always is.
    #[cfg(target_os = "linux")]
    ipc::expect_untrusted_messages();
    let (server, token) = IpcOneShotServer::<Hello>::new()?;
    let process = spawn(&token)?;
    #[cfg(target_os = "linux")]
    let id = process.0.id();
    #[cfg(target_os = "macos")]
    let id = process.id();

    // A process that ends before it has said anything would keep us waiting for ever.
    let is_there = Arc::new(AtomicBool::new(false));
    let watched = is_there.clone();
    thread::Builder::new().name("VoiceStart".into()).spawn(move || {
        while !watched.load(Ordering::Relaxed) {
            if sanderling_sandbox::has_ended(id) && !watched.load(Ordering::Relaxed) {
                if let Ok(sender) = IpcSender::<Hello>::connect(token) {
                    let _ = sender.send(Err("the process ended at once".into()));
                }
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    })?;
    let hello = server.accept();
    is_there.store(true, Ordering::Relaxed);
    let (_, hello) = hello.map_err(|error| io::Error::other(error.to_string()))?;
    let jobs = hello.map_err(io::Error::other)?;
    Ok(Speaker { jobs, _process: process })
}

/// What a program does that was started with [`PROCESS`] and this token. It returns when the browser
/// has no more use for it.
pub fn run(token: String, _last_error: fn() -> Option<String>) {
    match join(token) {
        Ok(jobs) => speaker::serve(&jobs),
        Err(error) => eprintln!("The voice has not started: {error}"),
    }
}

#[cfg(windows)]
fn join(token: String) -> io::Result<IpcReceiver<Job>> {
    let end: usize = token.parse().map_err(io::Error::other)?;
    // SAFETY: the browser has made this handle for us, and nothing else knows its number.
    unsafe { ipc::join_browser(end as *mut _) }
}

#[cfg(unix)]
fn join(token: String) -> io::Result<IpcReceiver<Job>> {
    // SAFETY: nothing has run in this process yet.
    #[cfg(target_os = "linux")]
    unsafe {
        sanderling_sandbox::close_inherited()?;
    }
    #[cfg(target_os = "linux")]
    ipc::expect_untrusted_messages();
    let (jobs, receiver) = ipc::channel()?;
    let browser = IpcSender::<Hello>::connect(token)?;
    // It needs as little as the process that reads what servers send: nothing but its channels.
    if let Err(error) = sanderling_sandbox::confine(sanderling_sandbox::Kind::Network) {
        let _ = browser.send(Err(error.to_string()));
        return Err(error);
    }
    browser.send(Ok(jobs)).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(receiver)
}
