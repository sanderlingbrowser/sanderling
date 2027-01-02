/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
use std::ffi::OsStr;
use std::env;
#[cfg(not(target_os = "macos"))]
use std::process;

#[cfg(any(
    target_os = "macos",
    all(
        not(target_os = "windows"),
        not(target_os = "ios"),
        not(target_os = "android"),
        not(target_env = "ohos"),
        not(target_arch = "arm"),
        not(target_arch = "aarch64"),
        not(target_arch = "riscv32"),
        not(target_arch = "riscv64")
    )
))]
use gaol::profile::{Operation, PathPattern, Profile};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericReceiver};
use servo_base::id::ScriptEventLoopId;
use servo_config::opts::Opts;
use servo_config::prefs::Preferences;

use crate::event_loop::NewScriptEventLoopProcessInfo;

/// Sanderling: the first argument of a process with decoders.
pub const DECODER_PROCESS: &str = "--decoder-process";

/// Sanderling: the first argument of the process with WebGL, and of those with WebGPU.
pub const GRAPHICS_PROCESS: &str = "--graphics-process";

/// Sanderling: the first argument of a process that draws pages.
pub const DRAWING_PROCESS: &str = "--drawing-process";

/// Sanderling: the first argument of the process that reads what servers send.
pub const NETWORK_PROCESS: &str = "--network-process";

/// Sanderling: waits until the process has ended.
struct Ended(crate::process_manager::Process);

/// Sanderling: the processes without pages, and the event loop that those with decoders are for.
static HELPERS: Mutex<Vec<(u32, Option<ScriptEventLoopId>)>> = Mutex::new(Vec::new());

/// Sanderling: see [`HELPERS`].
pub(crate) fn helpers() -> Vec<(u32, Option<ScriptEventLoopId>)> {
    HELPERS.lock().clone()
}

impl Drop for Ended {
    fn drop(&mut self) {
        // First, as the system can give its number to another program once it has ended.
        let id = self.0.pid();
        HELPERS.lock().retain(|(helper, _)| *helper != id);
        self.0.wait();
    }
}

/// Sanderling: starts a process with decoders for the pages of this event loop. It ends with the
/// result.
pub(crate) fn start_decoders(event_loop: ScriptEventLoopId) -> Option<sanderling_media::Decoders> {
    let (sender, jobs) = generic_channel::channel()?;
    let process = start_helper(Some(event_loop), |opts, prefs| {
        UnprivilegedContent::Decoders(DecodersContent { opts, prefs, jobs })
    })?;
    let process = Box::new(process);
    Some(sanderling_media::Decoders { jobs: sender, process })
}

/// Sanderling: starts a process with WebGL. Whoever drops the result waits for its end.
#[cfg(feature = "webgl")]
pub fn start_graphics(content: webgl::apart::Content) -> Option<Box<dyn Send>> {
    start_helper(None, |opts, prefs| {
        UnprivilegedContent::Graphics(GraphicsContent { opts, prefs, content })
    })
    .map(|process| Box::new(process) as _)
}

/// Sanderling: starts a process with WebGPU. Whoever drops the result waits for its end.
#[cfg(feature = "webgpu")]
pub fn start_webgpu(content: webgpu::apart::Content) -> Option<Box<dyn Send>> {
    start_helper(None, |opts, prefs| {
        UnprivilegedContent::WebGpu(WebGpuContent { opts, prefs, content })
    })
    .map(|process| Box::new(process) as _)
}

/// Sanderling: starts a process that draws pages. Whoever drops the result waits for its end.
#[cfg(feature = "webgl")]
pub fn start_drawing(content: paint::apart::Content) -> Option<Box<dyn Send>> {
    start_helper(None, |opts, prefs| {
        UnprivilegedContent::Drawing(DrawingContent { opts, prefs, content })
    })
    .map(|process| Box::new(process) as _)
}

/// Sanderling: starts the process that reads what servers send, and returns its number as well.
pub fn start_network(content: net::apart::Content) -> Option<(Box<dyn Send>, u32)> {
    let process = start_helper(None, |opts, prefs| {
        UnprivilegedContent::Network(NetworkContent { opts, prefs, content })
    })?;
    let number = process.0.pid();
    Some((Box::new(process), number))
}

fn start_helper(
    event_loop: Option<ScriptEventLoopId>,
    content: impl FnOnce(Opts, Box<Preferences>) -> UnprivilegedContent,
) -> Option<Ended> {
    let content = content(
        (*servo_config::opts::get()).clone(),
        Box::new(servo_config::prefs::get().clone()),
    );
    let argument = content.argument();
    match spawn_multiprocess(content) {
        Ok(process) => {
            HELPERS.lock().push((process.pid(), event_loop));
            Some(Ended(process))
        },
        Err(error) => {
            log::error!("Could not start a process ({argument}): {error}");
            None
        },
    }
}

#[derive(Deserialize, Serialize)]
#[expect(clippy::large_enum_variant)]
pub enum UnprivilegedContent {
    ScriptEventLoop(NewScriptEventLoopProcessInfo),
    /// Sanderling: no pages, but the decoders for the films and the sound of one page process.
    Decoders(DecodersContent),
    /// Sanderling: no pages, but WebGL for all of them.
    #[cfg(feature = "webgl")]
    Graphics(GraphicsContent),
    /// Sanderling: no pages, but what one window shows of them.
    #[cfg(feature = "webgl")]
    Drawing(DrawingContent),
    /// Sanderling: no pages, but what servers send to all of them.
    Network(NetworkContent),
    /// Sanderling: no pages, but WebGPU for those of one page process.
    #[cfg(feature = "webgpu")]
    WebGpu(WebGpuContent),
}

/// Sanderling: all that a process with WebGPU gets.
#[cfg(feature = "webgpu")]
#[derive(Deserialize, Serialize)]
pub struct WebGpuContent {
    pub opts: Opts,
    pub prefs: Box<Preferences>,
    pub content: webgpu::apart::Content,
}

/// Sanderling: all that the process for the network gets.
#[derive(Deserialize, Serialize)]
pub struct NetworkContent {
    pub opts: Opts,
    pub prefs: Box<Preferences>,
    pub content: net::apart::Content,
}

/// Sanderling: all that the process with WebGL gets.
#[cfg(feature = "webgl")]
#[derive(Deserialize, Serialize)]
pub struct GraphicsContent {
    pub opts: Opts,
    pub prefs: Box<Preferences>,
    pub content: webgl::apart::Content,
}

/// Sanderling: all that a process that draws pages gets.
#[cfg(feature = "webgl")]
#[derive(Deserialize, Serialize)]
pub struct DrawingContent {
    pub opts: Opts,
    pub prefs: Box<Preferences>,
    pub content: paint::apart::Content,
}

/// Sanderling: all that a process with decoders gets.
#[derive(Deserialize, Serialize)]
pub struct DecodersContent {
    pub opts: Opts,
    pub prefs: Box<Preferences>,
    pub jobs: GenericReceiver<sanderling_media::Job>,
}

impl UnprivilegedContent {
    pub fn opts(&self) -> Opts {
        match self {
            UnprivilegedContent::ScriptEventLoop(content) => content.opts.clone(),
            UnprivilegedContent::Decoders(content) => content.opts.clone(),
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Graphics(content) => content.opts.clone(),
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Drawing(content) => content.opts.clone(),
            UnprivilegedContent::Network(content) => content.opts.clone(),
            #[cfg(feature = "webgpu")]
            UnprivilegedContent::WebGpu(content) => content.opts.clone(),
        }
    }

    pub fn prefs(&self) -> &Preferences {
        match self {
            UnprivilegedContent::ScriptEventLoop(content) => &content.prefs,
            UnprivilegedContent::Decoders(content) => &content.prefs,
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Graphics(content) => &content.prefs,
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Drawing(content) => &content.prefs,
            UnprivilegedContent::Network(content) => &content.prefs,
            #[cfg(feature = "webgpu")]
            UnprivilegedContent::WebGpu(content) => &content.prefs,
        }
    }

    /// Sanderling: whether the new process gets the driver of the graphics card.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    fn has_driver(&self) -> bool {
        match self {
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Graphics(_) | UnprivilegedContent::Drawing(_) => true,
            #[cfg(feature = "webgpu")]
            UnprivilegedContent::WebGpu(_) => true,
            _ => false,
        }
    }

    /// Sanderling: which other variables the new process gets, if the user has set them.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    fn variables(&self) -> &'static [&'static str] {
        match self {
            // Where the driver is and which one, and switches for tests.
            _ if self.has_driver() => &[
                "LIBGL_ALWAYS_SOFTWARE",
                "GALLIUM_DRIVER",
                "__EGL_VENDOR_LIBRARY_FILENAMES",
                "VK_DRIVER_FILES",
                "VK_ICD_FILENAMES",
                "VK_LOADER_DRIVERS_SELECT",
                "MESA_VK_DEVICE_SELECT",
                "DRI_PRIME",
                "__NV_PRIME_RENDER_OFFLOAD",
                "SANDERLING_WEBGL_COPY",
                "SANDERLING_WEBGL_FORESIGHT",
            ],
            // The same for the decoders of the card.
            UnprivilegedContent::Decoders(_) => &[
                "SANDERLING_HARDWARE_DECODING",
                "SANDERLING_RENDER_NODE",
                "LIBVA_DRIVER_NAME",
                "LIBVA_DRIVERS_PATH",
            ],
            _ => &[],
        }
    }

    /// Sanderling: what the user has chosen and the new process has to know before it locks itself
    /// in. These count more than the variables of the same names.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    fn choices(&self) -> Option<(std::ffi::OsString, std::ffi::OsString)> {
        let is_off = matches!(self, UnprivilegedContent::Decoders(_)) &&
            !sanderling_media::hardware_decoding();
        is_off.then(|| ("SANDERLING_HARDWARE_DECODING".into(), "0".into()))
    }

    /// Sanderling: tells the new process what it is for, before it gets this. The sandbox depends
    /// on it.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    fn argument(&self) -> &'static str {
        match self {
            UnprivilegedContent::Decoders(_) => DECODER_PROCESS,
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Graphics(_) => GRAPHICS_PROCESS,
            #[cfg(feature = "webgl")]
            UnprivilegedContent::Drawing(_) => DRAWING_PROCESS,
            UnprivilegedContent::Network(_) => NETWORK_PROCESS,
            #[cfg(feature = "webgpu")]
            UnprivilegedContent::WebGpu(_) => GRAPHICS_PROCESS,
            _ => "--content-process",
        }
    }
}

/// Our content process sandbox profile on Mac. As restrictive as possible.
#[cfg(target_os = "macos")]
pub fn content_process_sandbox_profile() -> Profile {
    use std::path::PathBuf;

    use embedder_traits::resources;
    use gaol::platform;

    let mut operations = vec![
        Operation::FileReadAll(PathPattern::Literal(PathBuf::from("/dev/urandom"))),
        Operation::FileReadAll(PathPattern::Subpath(PathBuf::from("/Library/Fonts"))),
        Operation::FileReadAll(PathPattern::Subpath(PathBuf::from("/System/Library/Fonts"))),
        Operation::FileReadAll(PathPattern::Subpath(PathBuf::from(
            "/System/Library/Frameworks/ApplicationServices.framework",
        ))),
        Operation::FileReadAll(PathPattern::Subpath(PathBuf::from(
            "/System/Library/Frameworks/CoreGraphics.framework",
        ))),
        Operation::FileReadMetadata(PathPattern::Literal(PathBuf::from("/"))),
        Operation::FileReadMetadata(PathPattern::Literal(PathBuf::from("/Library"))),
        Operation::FileReadMetadata(PathPattern::Literal(PathBuf::from("/System"))),
        Operation::FileReadMetadata(PathPattern::Literal(PathBuf::from("/etc"))),
        Operation::SystemInfoRead,
        Operation::PlatformSpecific(platform::macos::Operation::MachLookup(
            b"com.apple.FontServer".to_vec(),
        )),
    ];

    operations.extend(
        resources::sandbox_access_files()
            .into_iter()
            .map(|p| Operation::FileReadAll(PathPattern::Literal(p))),
    );
    operations.extend(
        resources::sandbox_access_files_dirs()
            .into_iter()
            .map(|p| Operation::FileReadAll(PathPattern::Subpath(p))),
    );

    Profile::new(operations).expect("Failed to create sandbox profile!")
}

/// Our content process sandbox profile on Linux. As restrictive as possible.
#[cfg(all(
    not(target_os = "macos"),
    not(target_os = "windows"),
    not(target_os = "ios"),
    not(target_os = "android"),
    not(target_env = "ohos"),
    not(target_arch = "arm"),
    not(target_arch = "aarch64"),
    not(target_arch = "riscv32"),
    not(target_arch = "riscv64")
))]
pub fn content_process_sandbox_profile() -> Profile {
    use std::path::PathBuf;

    use embedder_traits::resources;

    let mut operations = vec![Operation::FileReadAll(PathPattern::Literal(PathBuf::from(
        "/dev/urandom",
    )))];

    operations.extend(
        resources::sandbox_access_files()
            .into_iter()
            .map(|p| Operation::FileReadAll(PathPattern::Literal(p))),
    );
    operations.extend(
        resources::sandbox_access_files_dirs()
            .into_iter()
            .map(|p| Operation::FileReadAll(PathPattern::Subpath(p))),
    );

    Profile::new(operations).expect("Failed to create sandbox profile!")
}

#[cfg(any(
    target_os = "windows",
    target_os = "ios",
    target_os = "android",
    target_env = "ohos",
    target_arch = "arm",
    target_arch = "riscv32",
    target_arch = "riscv64",

    // exclude apple arm devices
    all(target_arch = "aarch64", not(target_os = "macos"))
))]
pub fn content_process_sandbox_profile() {
    log::error!("Sandboxed multiprocess is not supported on this platform.");
    process::exit(1);
}

/// Sanderling: the time zone and the language of the computer, which the JavaScript engine looks for
/// in the environment first. The sandbox may keep it from asking the system.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn place() -> impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)> {
    let time_zone = env::var_os("TZ").or_else(|| {
        let zone = jiff::tz::TimeZone::try_system().ok()?;
        zone.iana_name().map(Into::into)
    });
    let language = net_traits::get_current_locale().0.as_str();
    time_zone
        .map(|zone| ("TZ".into(), zone))
        .into_iter()
        .chain([("LANG".into(), language.into())])
}

/// Sanderling: keeps why the sandbox does not work here, for the user.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn note_sandbox(error: Option<&impl ToString>) {
    if let Ok(mut note) = embedder_traits::NO_SANDBOX.lock() {
        *note = error.map(ToString::to_string);
    }
}

/// Sanderling: the process runs in a sandbox. It can use nothing of the computer but its channels
/// to the browser, see `gateway`.
#[cfg(target_os = "windows")]
pub fn spawn_multiprocess(
    content: UnprivilegedContent,
) -> Result<crate::process_manager::Process, ipc_channel::IpcError> {
    if content.has_driver() {
        static DRIVERS: std::sync::Once = std::sync::Once::new();
        DRIVERS.call_once(|| {
            for (file, error) in sanderling_sandbox::open_vulkan_drivers() {
                log::warn!("WebGL may not find a driver: {}: {error}", file.display());
            }
        });
    }
    let (link, sender) = ipc_channel::ipc::link_to_content_process()?;
    let content_end = link.content_end();
    let environment: Vec<_> = ["RUST_BACKTRACE", "RUST_LOG", "SANDERLING_SLOW_STEPS"]
        .into_iter()
        .chain(content.variables().iter().copied())
        .filter_map(|name| Some((name.into(), env::var_os(name)?)))
        .chain(content.choices())
        .chain(place())
        .collect();
    let child = sanderling_sandbox::spawn(
        &content_program(),
        &[content.argument(), &(content_end as usize).to_string()],
        &environment,
        &[content_end],
        sanderling_sandbox::error_output(),
        match content {
            UnprivilegedContent::Decoders(_) => sanderling_sandbox::Policy::for_decoders(),
            _ if content.has_driver() => sanderling_sandbox::Policy::for_graphics(),
            UnprivilegedContent::Network(_) => sanderling_sandbox::Policy::for_network(),
            _ => sanderling_sandbox::Policy::default(),
        },
        |process| link.serve(process.try_clone()?),
    );
    note_sandbox(child.as_ref().err());
    let child = child?;
    sender.send(content)?;
    Ok(crate::process_manager::Process::Confined(child))
}

/// Sanderling: the process locks itself in as its first step, see `run_content_process`. It can use
/// nothing of the computer but its channels to the browser, see `gateway`.
#[cfg(any(all(target_os = "linux", not(target_env = "ohos")), target_os = "macos"))]
pub fn spawn_multiprocess(
    content: UnprivilegedContent,
) -> Result<crate::process_manager::Process, ipc_channel::IpcError> {
    use ipc_channel::ipc::{IpcOneShotServer, IpcSender};

    // On macOS, shared memory arrives as a copy, and messages are always checked.
    #[cfg(target_os = "linux")]
    ipc_channel::ipc::expect_untrusted_messages();
    let (server, token) = IpcOneShotServer::<Result<IpcSender<UnprivilegedContent>, String>>::new()?;
    // Programs can have secrets in their environment. A page must not find them there.
    let environment = ["RUST_BACKTRACE", "RUST_LOG", "SANDERLING_SLOW_STEPS", "LD_LIBRARY_PATH", "LD_PRELOAD"]
        .into_iter()
        .chain(content.variables().iter().copied())
        .filter_map(|name| Some((name.into(), env::var_os(name)?)))
        .chain(content.choices())
        .chain(place());
    let arguments = [content.argument(), &token];
    let errors = sanderling_sandbox::error_output();
    #[cfg(target_os = "linux")]
    let mut process = {
        let errors = errors.and_then(|errors| errors.try_clone_to_owned().ok());
        let child = process::Command::new(content_program())
            .args(arguments)
            .env_clear()
            .envs(environment)
            .stdin(process::Stdio::null())
            .stdout(process::Stdio::null())
            .stderr(errors.map_or_else(process::Stdio::null, Into::into))
            .spawn()?;
        crate::process_manager::Process::Unsandboxed(child)
    };
    #[cfg(target_os = "macos")]
    let mut process = {
        let environment: Vec<_> = environment.collect();
        let child =
            sanderling_sandbox::spawn(&content_program(), &arguments, &environment, errors)?;
        crate::process_manager::Process::Confined(child)
    };
    let is_connected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    answer_for_the_dead(process.pid(), token.clone(), is_connected.clone())?;
    let answer = server.accept();
    is_connected.store(true, std::sync::atomic::Ordering::Relaxed);
    let (_receiver, answer) = answer.map_err(|error| std::io::Error::other(error.to_string()))?;
    note_sandbox(answer.as_ref().err());
    match answer {
        Ok(sender) => sender.send(content)?,
        Err(reason) => {
            process.wait();
            return Err(std::io::Error::other(reason).into());
        },
    }
    Ok(process)
}

/// Sanderling: a process that ends before it has connected would keep the browser waiting for ever.
/// This connects in its place and says so.
#[cfg(any(all(target_os = "linux", not(target_env = "ohos")), target_os = "macos"))]
fn answer_for_the_dead(
    process: u32,
    token: String,
    is_connected: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<()> {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use ipc_channel::ipc::IpcSender;

    std::thread::Builder::new()
        .name("ProcessStart".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            while !is_connected.load(Ordering::Relaxed) {
                if sanderling_sandbox::has_ended(process) && !is_connected.load(Ordering::Relaxed) {
                    let sender = IpcSender::<Result<IpcSender<UnprivilegedContent>, String>>::connect(token);
                    if let Ok(sender) = sender {
                        let _ = sender.send(Err("The process ended at once".to_owned()));
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
        .map(drop)
}

#[cfg(any(
    target_os = "android",
    target_env = "ohos",
    all(target_arch = "arm", not(target_os = "linux")),
    all(target_arch = "aarch64", not(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos"
    ))),
))]
pub fn spawn_multiprocess(
    content: UnprivilegedContent,
) -> Result<crate::process_manager::Process, ipc_channel::IpcError> {
    use ipc_channel::ipc::{IpcOneShotServer, IpcSender};
    // Note that this function can panic, due to process creation,
    // avoiding this panic would require a mechanism for dealing
    // with low-resource scenarios.
    let (server, token) = IpcOneShotServer::<Result<IpcSender<UnprivilegedContent>, String>>::new()
        .expect("Failed to create IPC one-shot server.");

    let path_to_self = content_program();
    let mut child_process = process::Command::new(path_to_self);
    setup_common(&mut child_process, token);

    #[allow(clippy::zombie_processes)]
    let child = child_process
        .spawn()
        .expect("Failed to start unsandboxed child process!");

    let (_receiver, sender) = server.accept().expect("Server failed to accept.");
    let sender = sender.map_err(std::io::Error::other)?;
    sender.send(content)?;

    Ok(crate::process_manager::Process::Unsandboxed(child))
}

#[cfg(all(
    not(target_os = "linux"),
    not(target_os = "macos"),
    not(target_os = "windows"),
    not(target_os = "ios"),
    not(target_os = "android"),
    not(target_env = "ohos"),
    not(target_arch = "arm"),
    not(target_arch = "aarch64"),
    not(target_arch = "riscv32"),
    not(target_arch = "riscv64")
))]
pub fn spawn_multiprocess(
    content: UnprivilegedContent,
) -> Result<crate::process_manager::Process, ipc_channel::IpcError> {
    use gaol::sandbox::{self, Sandbox, SandboxMethods};
    use ipc_channel::ipc::{IpcOneShotServer, IpcSender};

    // TODO: Move this impl out of the function. It is only currently here to avoid
    // duplicating the feature flagging.
    #[allow(non_local_definitions)]
    impl CommandMethods for gaol::sandbox::Command {
        fn arg<T>(&mut self, arg: T)
        where
            T: AsRef<OsStr>,
        {
            self.arg(arg);
        }

        fn env<T, U>(&mut self, key: T, val: U)
        where
            T: AsRef<OsStr>,
            U: AsRef<OsStr>,
        {
            self.env(key, val);
        }
    }

    // Note that this function can panic, due to process creation,
    // avoiding this panic would require a mechanism for dealing
    // with low-resource scenarios.
    let (server, token) = IpcOneShotServer::<Result<IpcSender<UnprivilegedContent>, String>>::new()
        .expect("Failed to create IPC one-shot server.");

    // If there is a sandbox, use the `gaol` API to create the child process.
    let process = if content.opts().sandbox {
        let mut command = sandbox::Command::me().expect("Failed to get current sandbox.");
        setup_common(&mut command, token);

        let profile = content_process_sandbox_profile();
        crate::process_manager::Process::Sandboxed(
            Sandbox::new(profile)
                .start(&mut command)
                .expect("Failed to start sandboxed child process!")
                .pid as u32,
        )
    } else {
        let path_to_self = content_program();
        let mut child_process = process::Command::new(path_to_self);
        setup_common(&mut child_process, token);

        crate::process_manager::Process::Unsandboxed(
            child_process
                .spawn()
                .expect("Failed to start unsandboxed child process!"),
        )
    };

    let (_receiver, sender) = server.accept().expect("Server failed to accept.");
    let sender = sender.map_err(std::io::Error::other)?;
    sender.send(content)?;

    Ok(process)
}

#[cfg(target_os = "ios")]
pub fn spawn_multiprocess(_content: UnprivilegedContent) -> Result<Process, Error> {
    log::error!("Multiprocess is not supported on iOS.");
    process::exit(1);
}

/// Sanderling: the program that runs pages. It is the browser itself, except in tests, which are
/// other programs.
fn content_program() -> std::path::PathBuf {
    env::var_os(CONTENT_PROGRAM)
        .map(Into::into)
        .unwrap_or_else(|| {
            // An update of the system can have replaced the file. This is still the program that
            // runs, and speaks the same language as the browser.
            if cfg!(target_os = "linux") {
                return "/proc/self/exe".into();
            }
            env::current_exe().expect("Failed to get current executor.")
        })
}

/// Sanderling: if this is set, tests run pages in processes of their own, with that program.
pub const CONTENT_PROGRAM: &str = "SANDERLING_CONTENT_PROGRAM";

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn setup_common<C: CommandMethods>(command: &mut C, token: String) {
    C::arg(command, "--content-process");
    C::arg(command, token);

    if let Ok(value) = env::var("RUST_BACKTRACE") {
        C::env(command, "RUST_BACKTRACE", value);
    }

    if let Ok(value) = env::var("RUST_LOG") {
        C::env(command, "RUST_LOG", value);
    }
}

/// A trait to unify commands launched as multiprocess with or without a sandbox.
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
trait CommandMethods {
    /// A command line argument.
    fn arg<T>(&mut self, arg: T)
    where
        T: AsRef<OsStr>;

    /// An environment variable.
    fn env<T, U>(&mut self, key: T, val: U)
    where
        T: AsRef<OsStr>,
        U: AsRef<OsStr>;
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
impl CommandMethods for process::Command {
    fn arg<T>(&mut self, arg: T)
    where
        T: AsRef<OsStr>,
    {
        self.arg(arg);
    }

    fn env<T, U>(&mut self, key: T, val: U)
    where
        T: AsRef<OsStr>,
        U: AsRef<OsStr>,
    {
        self.env(key, val);
    }
}
