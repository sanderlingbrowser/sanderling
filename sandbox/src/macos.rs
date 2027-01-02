//! What holds a page process on macOS. It gives up its rights itself, before it knows anything about
//! a page, with the sandbox of the system ("Seatbelt") that other browsers use as well.

use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_int};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

/// What a process is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Has a JavaScript engine, which makes machine code, and draws text.
    Pages,
    /// Has the decoders of the system.
    Decoders,
    /// Has the driver of the graphics card.
    Graphics,
    /// Has the driver as well, and draws whole pages with OpenGL.
    Drawing,
    /// Reads what servers send, from connections that it is given. It cannot open any itself.
    Network,
}

/// What every process may do. Everything else is refused: files, the network, other programs and
/// processes, the services of the system, devices, the clipboard, the screen.
///
/// The first operations are allowed even with `deny default`, so they are named.
const RULES: &str = r##"(version 1)
(deny default)
(deny process-info* nvram* iokit-get-properties distributed-notification-post)

; About itself.
; With how much memory it uses, by which it knows when to clean up.
(allow process-info-pidinfo process-info-rusage process-info-setcontrol (target self))
(allow signal (target self))

; What kind of computer this is. Not its name, kern.hostname.
(allow sysctl-read
    (sysctl-name-regex #"^hw\.")
    (sysctl-name-regex #"^machdep\.cpu\.")
    (sysctl-name "kern.osproductversion")
    (sysctl-name "kern.osrelease")
    (sysctl-name "kern.ostype")
    (sysctl-name "kern.osversion")
    (sysctl-name "kern.version")
    (sysctl-name "vm.loadavg"))

; Parts of the system that load others when they are first used. They are the same on all computers.
(allow file-read* file-map-executable
    (subpath "/System/Library/Frameworks")
    (subpath "/System/Library/PrivateFrameworks")
    (subpath "/System/Cryptexes/OS")
    (subpath "/System/Volumes/Preboot/Cryptexes/OS")
    (subpath "/usr/lib"))
(allow file-read*
    (literal "/dev/null")
    (literal "/dev/random")
    (literal "/dev/urandom")
    (subpath "/usr/share/icu"))

; The clocks of the world, for the time zone that the browser names.
(allow file-read*
    (subpath "/usr/share/zoneinfo")
    (subpath "/private/var/db/timezone"))
(allow file-read-metadata (literal "/var"))
"##;

const CODE_RULES: &str = r##"
(if (defined? 'dynamic-code-generation) (allow dynamic-code-generation))
"##;

const FONT_RULES: &str = r##"
; Fonts, and the service that knows which there are.
(allow file-read*
    (subpath "/Library/Fonts")
    (subpath "/System/Library/Fonts")
    (regex #"^/System/Library/AssetsV2/com_apple_MobileAsset_Font[0-9]*/"))
(allow mach-lookup
    (global-name "com.apple.FontObjectsServer")
    (global-name "com.apple.fonts"))
"##;

const DECODER_RULES: &str = r##"
; The system decodes films in a process of its own, and lists there what it has for sound. It checks
; the signature of its decoders before it uses them. Pictures for calls are encoded in another one.
(allow mach-lookup
    (global-name "com.apple.coremedia.videodecoder")
    (xpc-service-name "com.apple.coremedia.videodecoder")
    (global-name "com.apple.coremedia.videoencoder")
    (xpc-service-name "com.apple.coremedia.videoencoder")
    (global-name "com.apple.trustd.agent")
    (global-name "com.apple.audio.AudioComponentRegistrar"))
; The system's decoders for sound, which it loads when one is used.
(allow file-read* file-map-executable
    (subpath "/System/Library/Components")
    (subpath "/System/Library/Extensions")
    (subpath "/System/Library/Video/Plug-Ins"))
; The chip's decoder, and the pictures that it shares. A Mac inside another one has its own.
(allow iokit-open
    (iokit-registry-entry-class
        "AppleM2ScalerParavirtDriver"
        "AppleVideoToolboxParavirtualizationDriver")
    (iokit-user-client-class
        "AppleVideoToolboxParavirtualizationUserClient"
        "IOSurfaceAcceleratorParavirtClient"
        "IOSurfaceRootUserClient"))
(allow iokit-get-properties)
"##;

const GRAPHICS_RULES: &str = r##"
; Metal: the driver, the memory that is shared with the browser, and the service that translates
; shaders.
(allow iokit-open
    (iokit-connection "IOAccelerator")
    (iokit-user-client-class
        "AGPMClient"
        "AGXDeviceUserClient"
        "AppleGraphicsControlClient"
        "AppleGraphicsPolicyClient"
        "AppleMGPUPowerControlClient"
        "AppleParavirtDeviceUserClient"
        "IOAccelerationUserClient"
        "IOSurfaceRootUserClient"))
(allow iokit-get-properties)
(allow mach-lookup
    (global-name "com.apple.CARenderServer")
    (global-name "com.apple.gpumemd.source")
    (global-name "com.apple.MTLCompilerService")
    (xpc-service-name "com.apple.MTLCompilerService"))
(allow sysctl-read (sysctl-name-regex #"^kern\.(memorystatus_level|osvariant_status|maxfilesperproc)$"))
(allow file-read* file-map-executable
    (subpath "/System/Library/Extensions")
    (subpath "/Library/GPUBundles"))
(allow file-read* (literal "/System/Library/CoreServices/SystemVersion.plist"))
(allow process-info-pidinfo process-info-setcontrol (target self))
"##;

const OPENGL_RULES: &str = r##"
; The service that translates the shaders of OpenGL, and where it puts them.
(allow mach-lookup (global-name "com.apple.cvmsServ"))
(allow file-read* file-map-executable (subpath "/private/var/db/CVMS"))
"##;

unsafe extern "C" {
    // Apple calls these outdated, and has no other way for a program that locks itself in.
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleGetMainBundle() -> *const std::ffi::c_void;
}

/// Locks this process in for good. It keeps its channels, and otherwise cannot open files, connect
/// to anything, start programs, or reach other processes.
pub fn confine(kind: Kind) -> io::Result<()> {
    // The system's parts for graphics ask where this program is, and crash without an answer. The
    // system keeps the first one.
    if matches!(kind, Kind::Decoders | Kind::Graphics | Kind::Drawing) {
        // SAFETY: may be called at any time, and what it returns stays with the system.
        unsafe { CFBundleGetMainBundle() };
    }
    let mut rules = RULES.to_owned();
    for part in match kind {
        Kind::Pages => &[CODE_RULES, FONT_RULES][..],
        Kind::Decoders => &[DECODER_RULES],
        Kind::Graphics => &[GRAPHICS_RULES],
        Kind::Drawing => &[GRAPHICS_RULES, OPENGL_RULES, FONT_RULES],
        Kind::Network => &[],
    } {
        rules += part;
    }
    // The fonts that the user has added.
    if matches!(kind, Kind::Pages | Kind::Drawing)
        && let Some(folder) = std::env::home_dir().and_then(|home| home.canonicalize().ok())
        && let Some(folder) = quoted(&folder.join("Library/Fonts"))
    {
        rules += &format!("(allow file-read* (subpath {folder}))\n");
    }
    let rules = CString::new(rules)?;
    let mut error = ptr::null_mut();
    // SAFETY: the text ends with a zero, and `error` can be written.
    if unsafe { sandbox_init(rules.as_ptr(), 0, &mut error) } == 0 {
        return Ok(());
    }
    if error.is_null() {
        return Err(io::Error::other("the system refused the sandbox"));
    }
    // SAFETY: the system has put a text there, which is freed once.
    let text = unsafe {
        let text = CStr::from_ptr(error).to_string_lossy().into_owned();
        sandbox_free_error(error);
        text
    };
    Err(io::Error::other(text))
}

/// A path as the rules want it. `None` if it has something that could end the quotes.
fn quoted(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let is_plain = !text.contains(|c: char| c.is_control() || matches!(c, '"' | '\\'));
    is_plain.then(|| format!("\"{text}\""))
}

/// A page process. It ends when this is dropped.
#[derive(Debug)]
pub struct Child {
    id: libc::pid_t,
    has_ended: bool,
}

impl Child {
    pub fn id(&self) -> u32 {
        self.id.cast_unsigned()
    }

    /// Ends it now. One that a page has taken over would not end when asked to.
    pub fn end(&mut self) {
        if self.has_ended {
            return;
        }
        self.has_ended = true;
        // SAFETY: nobody else waits for this process, so the number is still its own.
        unsafe {
            libc::kill(self.id, libc::SIGKILL);
            while libc::waitpid(self.id, ptr::null_mut(), 0) == -1
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.end();
    }
}

/// Starts a program that will lock itself in. It gets nothing that this process has open, except
/// for the place where it reports errors, and no variables but the given ones.
///
/// The standard library would pass on every file that a part of the system has opened without
/// care.
pub fn spawn(
    program: &Path,
    arguments: &[&str],
    environment: &[(OsString, OsString)],
    errors: Option<BorrowedFd>,
) -> io::Result<Child> {
    let program = CString::new(program.as_os_str().as_bytes())?;
    let mut texts = vec![program.clone()];
    for argument in arguments {
        texts.push(CString::new(*argument)?);
    }
    let mut variables = vec![];
    for (name, value) in environment {
        let variable = [name.as_os_str(), value.as_os_str()].join(OsStr::new("="));
        variables.push(CString::new(variable.as_bytes())?);
    }
    let pointers = |texts: &[CString]| -> Vec<*mut c_char> {
        let texts = texts.iter().map(|text| text.as_ptr().cast_mut());
        texts.chain([ptr::null_mut()]).collect()
    };
    let (arguments, variables) = (pointers(&texts), pointers(&variables));

    let mut actions = Actions::new()?;
    actions.open_nothing(libc::STDIN_FILENO, libc::O_RDONLY)?;
    actions.open_nothing(libc::STDOUT_FILENO, libc::O_WRONLY)?;
    match errors {
        // SAFETY: the actions exist, and the file is open.
        Some(errors) => check(unsafe {
            libc::posix_spawn_file_actions_adddup2(
                &mut actions.0,
                errors.as_raw_fd(),
                libc::STDERR_FILENO,
            )
        })?,
        None => actions.open_nothing(libc::STDERR_FILENO, libc::O_WRONLY)?,
    }
    let mut attributes = Attributes::new()?;
    attributes.set_flags(libc::POSIX_SPAWN_CLOEXEC_DEFAULT)?;

    let mut id = 0;
    // SAFETY: both lists end with a null pointer, and all texts live until the call returns.
    check(unsafe {
        libc::posix_spawn(
            &mut id,
            program.as_ptr(),
            &actions.0,
            &attributes.0,
            arguments.as_ptr(),
            variables.as_ptr(),
        )
    })?;
    Ok(Child {
        id,
        has_ended: false,
    })
}

/// These functions return the number of the error.
fn check(result: c_int) -> io::Result<()> {
    match result {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

struct Actions(libc::posix_spawn_file_actions_t);

impl Actions {
    fn new() -> io::Result<Self> {
        let mut actions = ptr::null_mut();
        // SAFETY: this fills them in.
        check(unsafe { libc::posix_spawn_file_actions_init(&mut actions) })?;
        Ok(Self(actions))
    }

    fn open_nothing(&mut self, file: c_int, mode: c_int) -> io::Result<()> {
        // SAFETY: the actions exist, and the path ends with a zero.
        check(unsafe {
            libc::posix_spawn_file_actions_addopen(
                &mut self.0,
                file,
                c"/dev/null".as_ptr(),
                mode,
                0,
            )
        })
    }
}

impl Drop for Actions {
    fn drop(&mut self) {
        // SAFETY: they exist, and are not used again.
        unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
    }
}

struct Attributes(libc::posix_spawnattr_t);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut attributes = ptr::null_mut();
        // SAFETY: this fills them in.
        check(unsafe { libc::posix_spawnattr_init(&mut attributes) })?;
        Ok(Self(attributes))
    }

    fn set_flags(&mut self, flags: c_int) -> io::Result<()> {
        let flags = libc::c_short::try_from(flags).expect("flags have 16 bits");
        // SAFETY: the attributes exist.
        check(unsafe { libc::posix_spawnattr_setflags(&mut self.0, flags) })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: they exist, and are not used again.
        unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
    }
}
