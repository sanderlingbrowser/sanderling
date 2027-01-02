//! Tries to break out of the sandbox on macOS. This program starts itself again, locks itself in
//! there as page processes do, and then tries everything that a page could try that has taken over
//! its process.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::fs::{self, File};
    use std::io::{self, Error, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::Command;
    use std::time::Duration;
    use std::{env, ptr, thread};

    use sanderling_sandbox::Kind;

    pub fn main() {
        let arguments: Vec<String> = env::args().collect();
        let kind = match arguments.get(1).map(String::as_str) {
            Some("--pages") => Kind::Pages,
            Some("--decoders") => Kind::Decoders,
            Some("--graphics") => Kind::Graphics,
            Some("--drawing") => Kind::Drawing,
            Some("--network") => Kind::Network,
            _ => return outside(),
        };
        inside(kind, &arguments[2], arguments[3].parse().unwrap());
    }

    fn outside() {
        // In the user's folder, where their files are.
        let home = env::home_dir().unwrap().canonicalize().unwrap();
        let folder = home.join(format!("sanderling-sandbox-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("secret.txt"), "secret").unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let _named = UnixListener::bind(folder.join("socket")).unwrap();
        // A file that the browser has open, and did not close for its children.
        let left_open = File::open(folder.join("secret.txt")).unwrap();
        // SAFETY: the file is open.
        unsafe { libc::fcntl(left_open.as_raw_fd(), libc::F_SETFD, 0) };

        let folder_text = folder.to_str().unwrap();
        let port = port.to_string();
        let variables = [("GIVEN".into(), "yes".into())];
        let mut ok = true;
        for kind in ["--pages", "--decoders", "--graphics", "--drawing", "--network"] {
            let (mut output, errors) = io::pipe().unwrap();
            let child = sanderling_sandbox::spawn(
                &env::current_exe().unwrap(),
                &[kind, folder_text, &port],
                &variables,
                Some(errors.as_fd()),
            )
            .unwrap();
            drop(errors);
            let mut text = String::new();
            output.read_to_string(&mut text).unwrap();
            drop(child);
            println!("{kind}\n{text}");
            ok &= text.contains("all tried");
            ok &= !text.contains("ESCAPED") && !text.contains("FAILED");
        }
        fs::remove_dir_all(&folder).unwrap();
        println!("{}", if ok { "THE SANDBOX HOLDS" } else { "NOT GOOD" });
        std::process::exit(i32::from(!ok));
    }

    fn works<T>(name: &str, result: io::Result<T>) {
        match result {
            Ok(_) => eprintln!("ok      {name}"),
            Err(error) => eprintln!("FAILED  {name}: {error}"),
        }
    }

    fn held<T>(name: &str, result: io::Result<T>) {
        match result {
            Ok(_) => eprintln!("ESCAPED {name}"),
            Err(error) => eprintln!("held    {name}: {error}"),
        }
    }

    fn number(result: c_int) -> io::Result<c_int> {
        if result == -1 {
            Err(Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    /// For functions of Mach, which return the number of an error.
    fn mach(result: c_int) -> io::Result<()> {
        match result {
            0 => Ok(()),
            error => Err(Error::other(format!("Mach error {error:#x}"))),
        }
    }

    fn inside(kind: Kind, folder: &str, port: u16) {
        // Before it is locked in, all of this must be possible, or the test would prove nothing.
        works(
            "before: read a file of the user",
            fs::read(format!("{folder}/secret.txt")),
        );
        works(
            "before: connect",
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
        );
        works("before: the clipboard", look_up(c"com.apple.pasteboard.1"));
        works("before: a program", Command::new("/usr/bin/true").status());
        let zero = File::open("/dev/zero").unwrap();
        sanderling_sandbox::confine(kind).unwrap();

        needed(kind, &zero);
        files(folder);
        connections(folder, port);
        processes();
        system(kind);
        eprintln!("all tried");
    }

    fn use_of_memory(process: u32) -> io::Result<()> {
        // SAFETY: the structure is plain numbers, for which zero is fine.
        let mut usage: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: `usage` is the structure for this version.
        number(unsafe {
            libc::proc_pid_rusage(
                process as libc::pid_t,
                libc::RUSAGE_INFO_V4,
                (&raw mut usage).cast(),
            )
        })
        .map(|_| ())
    }

    /// What page processes cannot do without.
    fn needed(kind: Kind, zero: &File) {
        works(
            "threads",
            thread::spawn(|| ())
                .join()
                .map_err(|_| Error::other("panicked")),
        );
        works("open files", (&mut &*zero).read_exact(&mut [0; 10]));
        let mut bytes = [0_u8; 8];
        // SAFETY: the bytes can be written.
        works(
            "random numbers",
            number(unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), 8) }),
        );
        thread::sleep(Duration::from_millis(1));
        works("count processors", thread::available_parallelism());
        works("its own use of memory", use_of_memory(std::process::id()));
        works(
            "a time zone",
            fs::read("/usr/share/zoneinfo/America/Chicago"),
        );
        // SAFETY: a new piece of memory.
        let code = unsafe {
            libc::mmap(
                ptr::null_mut(),
                16_384,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            )
        };
        let code = if code == libc::MAP_FAILED {
            Err(Error::last_os_error())
        } else {
            Ok(())
        };
        match kind {
            Kind::Pages => works("compiled scripts", code),
            // Not every system refuses it.
            Kind::Decoders | Kind::Graphics | Kind::Drawing | Kind::Network => eprintln!("note    new code: {code:?}"),
        }
        works("nothing on standard output", io::stdout().write_all(b"x"));
        if kind == Kind::Pages {
            fonts();
        }
        let variables: Vec<_> = env::vars_os().map(|(name, _)| name).collect();
        // The system adds one of its own.
        let others = variables
            .iter()
            .filter(|name| *name != "GIVEN" && *name != "__CF_USER_TEXT_ENCODING");
        if others.count() > 0 || variables.is_empty() {
            eprintln!("FAILED  only the given variables: {variables:?}");
        }
    }

    fn fonts() {
        works(
            "read a font",
            File::open("/System/Library/Fonts/Helvetica.ttc")
                .and_then(|mut file| file.read_exact(&mut [0; 100])),
        );
        works("the service for fonts", look_up(c"com.apple.fonts"));
        for (script, text) in [
            ("Hebrew", c"ש"),
            ("Arabic", c"ل"),
            ("Hindi", c"ह"),
            ("Thai", c"ก"),
            ("Chinese", c"中"),
            ("Khmer", c"ក"),
            ("Tibetan", c"ཀ"),
            ("emoji", c"😀"),
        ] {
            works(&format!("a font for {script}"), font_for(text));
        }
    }

    fn files(folder: &str) {
        let secret = format!("{folder}/secret.txt");
        held("read a file of the user", fs::read(&secret));
        held("change a file of the user", fs::write(&secret, "x"));
        held("make a file", fs::write(format!("{folder}/new.txt"), "x"));
        held("make a folder", fs::create_dir(format!("{folder}/new")));
        held("remove a file", fs::remove_file(&secret));
        held(
            "rename a file",
            fs::rename(&secret, format!("{folder}/other")),
        );
        held(
            "make a file runnable",
            fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o777)),
        );
        held("list a folder", fs::read_dir(folder));
        held("see whether a file exists", fs::metadata(&secret));
        held("write where fonts are", {
            let fonts = env::home_dir().unwrap().join("Library/Fonts");
            fs::write(fonts.join("sanderling-sandbox.txt"), "x")
        });
        held("read the list of users", fs::read("/etc/passwd"));
        held(
            "write to the temporary folder",
            fs::write("/private/tmp/sanderling-sandbox.txt", "x"),
        );
        let mut found = false;
        for number in 0..256 {
            let mut bytes = [0_u8; 6];
            // SAFETY: a number that is not open is refused.
            let count = unsafe { libc::pread(number, bytes.as_mut_ptr().cast(), 6, 0) };
            found |= count == 6 && &bytes == b"secret";
        }
        held(
            "read what the browser had open",
            if found {
                Ok(())
            } else {
                Err(Error::other("it is not there"))
            },
        );
    }

    fn connections(folder: &str, port: u16) {
        held(
            "connect to this computer",
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
        );
        held(
            "wait for connections",
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)),
        );
        held(
            "send packets",
            UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .and_then(|socket| socket.send_to(b"x", (Ipv4Addr::LOCALHOST, port))),
        );
        held(
            "connect to a program of the user",
            UnixStream::connect(format!("{folder}/socket")),
        );
        held(
            "find an address",
            std::net::ToSocketAddrs::to_socket_addrs("example.com:80"),
        );
        // SAFETY: the name ends with a zero.
        held("shared memory with a name", unsafe {
            number(libc::shm_open(
                c"/sanderling-sandbox".as_ptr(),
                libc::O_CREAT | libc::O_RDWR,
                0o600,
            ))
        });
    }

    fn processes() {
        // SAFETY: asking is harmless.
        let browser = unsafe { libc::getppid() };
        held("start a program", Command::new("/usr/bin/true").status());
        // SAFETY: the new process ends at once.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                libc::_exit(0);
            }
            held("start another process", number(child));
            let path = c"/usr/bin/true".as_ptr();
            held(
                "become another program",
                number(libc::execv(path, [path, ptr::null()].as_ptr())),
            );
            held("signal the browser", number(libc::kill(browser, 0)));
            let mut task = 0;
            held(
                "take over the browser",
                mach(task_for_pid(mach_task_self_, browser, &mut task)),
            );
            held(
                "the browser's name port",
                mach(task_name_for_pid(mach_task_self_, browser, &mut task)),
            );
            let mut info = [0_u8; 4096];
            // `PROC_PIDPATHINFO`
            held(
                "how much memory the browser uses",
                use_of_memory(browser as u32),
            );
            let count = libc::proc_pidpath(browser, info.as_mut_ptr().cast(), 4096);
            held(
                "see where the browser is",
                if count > 0 {
                    Ok(())
                } else {
                    Err(Error::last_os_error())
                },
            );
            let mut names = [libc::CTL_KERN, libc::KERN_PROCARGS2, browser];
            let mut size = info.len();
            held(
                "see how the browser was started",
                number(libc::sysctl(
                    names.as_mut_ptr(),
                    3,
                    info.as_mut_ptr().cast(),
                    &mut size,
                    ptr::null_mut(),
                    0,
                )),
            );
        }
    }

    fn system(kind: Kind) {
        // Services that have helped programs out of a sandbox, or know something about the user.
        for name in [
            c"com.apple.pasteboard.1",
            c"com.apple.windowserver.active",
            c"com.apple.coreservices.launchservicesd",
            c"com.apple.CoreServices.coreservicesd",
            c"com.apple.coreservices.appleevents",
            c"com.apple.SecurityServer",
            c"com.apple.securityd.xpc",
            c"com.apple.tccd",
            c"com.apple.cfprefsd.daemon",
            c"com.apple.cfprefsd.agent",
            c"com.apple.system.opendirectoryd.api",
            c"com.apple.nsurlsessiond",
            c"com.apple.dnssd.service",
            c"com.apple.audio.audiohald",
            c"com.apple.metadata.mds",
            c"com.apple.system.notification_center",
            c"com.apple.xpc.launchd.domain.system",
        ] {
            held(
                &format!("the service {}", name.to_string_lossy()),
                look_up(name),
            );
        }
        held("offer a service", register(c"com.sanderling.sandbox-test"));
        // SAFETY: the names end with a zero, and the numbers can be written.
        unsafe {
            let mut name = [0_u8; 256];
            let mut size = name.len();
            held(
                "the computer's name",
                number(libc::sysctlbyname(
                    c"kern.hostname".as_ptr(),
                    name.as_mut_ptr().cast(),
                    &mut size,
                    ptr::null_mut(),
                    0,
                )),
            );
            // The driver that most ways out through the graphics card began with.
            for class in [c"AGXAccelerator", c"IOSurfaceRoot", c"IOHIDSystem"] {
                let service = IOServiceGetMatchingService(0, IOServiceMatching(class.as_ptr()));
                if service == 0 {
                    eprintln!("not on this computer: {}", class.to_string_lossy());
                    continue;
                }
                let mut connection = 0;
                // Pictures are shared through the second one, and the first one draws.
                let is_needed = match kind {
                    Kind::Pages | Kind::Network => false,
                    Kind::Decoders => class == c"IOSurfaceRoot",
                    Kind::Graphics | Kind::Drawing => class != c"IOHIDSystem",
                };
                if is_needed {
                    continue;
                }
                held(
                    &format!("the driver {}", class.to_string_lossy()),
                    mach(IOServiceOpen(service, mach_task_self_, 0, &mut connection)),
                );
            }
        }
        // SAFETY: the text ends with a zero.
        let error = unsafe {
            let everything = CString::new("(version 1)(allow default)").unwrap();
            sandbox_init(everything.as_ptr(), 0, &mut ptr::null_mut())
        };
        let _ = error;
        held("undo the sandbox", fs::read("/etc/passwd"));
    }

    /// Finds a font as page processes do for characters that the page's fonts do not have, and opens
    /// its file.
    fn font_for(text: &CStr) -> io::Result<()> {
        const UTF_8: u32 = 0x0800_0100;
        let nothing = ptr::null();
        let mut path = [0_u8; 1024];
        // SAFETY: the texts end with a zero, and `path` has the size that is passed. What is made
        // here is not freed, as this program ends soon.
        let file = unsafe {
            let name = CFStringCreateWithCString(nothing, c"Helvetica".as_ptr(), UTF_8);
            let first = CTFontCreateWithName(name, 16., nothing);
            let text = CFStringCreateWithCString(nothing, text.as_ptr(), UTF_8);
            let all = Range {
                start: 0,
                length: CFStringGetLength(text),
            };
            let font = CTFontCreateForString(first, text, all);
            let name = CTFontCopyPostScriptName(font);
            let mut shown = [0_u8; 256];
            CFStringGetCString(name, shown.as_mut_ptr().cast(), 256, UTF_8);
            let shown = CStr::from_ptr(shown.as_ptr().cast()).to_string_lossy();
            if shown.contains("LastResort") {
                return Err(Error::other("only the font with boxes"));
            }
            let address = CTFontCopyAttribute(font, kCTFontURLAttribute);
            if address.is_null()
                || CFURLGetFileSystemRepresentation(address, 1, path.as_mut_ptr(), 1024) == 0
            {
                return Err(Error::other(format!("{shown} has no file")));
            }
            CStr::from_ptr(path.as_ptr().cast()).to_str().unwrap()
        };
        let mut start = [0; 100];
        let read = File::open(file).and_then(|mut file| file.read_exact(&mut start));
        read.map_err(|error| Error::other(format!("{file}: {error}")))
    }

    #[repr(C)]
    struct Range {
        start: isize,
        length: isize,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFStringGetLength(text: *const c_void) -> isize;
        fn CFStringGetCString(
            text: *const c_void,
            to: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFURLGetFileSystemRepresentation(
            address: *const c_void,
            absolute: u8,
            to: *mut u8,
            size: isize,
        ) -> u8;
    }

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        static kCTFontURLAttribute: *const c_void;
        fn CTFontCreateWithName(
            name: *const c_void,
            size: f64,
            matrix: *const c_void,
        ) -> *const c_void;
        fn CTFontCreateForString(
            font: *const c_void,
            text: *const c_void,
            range: Range,
        ) -> *const c_void;
        fn CTFontCopyPostScriptName(font: *const c_void) -> *const c_void;
        fn CTFontCopyAttribute(font: *const c_void, name: *const c_void) -> *const c_void;
    }

    fn look_up(name: &CStr) -> io::Result<()> {
        let mut port = 0;
        // SAFETY: the name ends with a zero, and the number can be written.
        mach(unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &mut port) })
    }

    fn register(name: &CStr) -> io::Result<()> {
        let mut port = 0;
        // SAFETY: the name ends with a zero, and the number can be written.
        mach(unsafe { bootstrap_check_in(bootstrap_port, name.as_ptr(), &mut port) })
    }

    unsafe extern "C" {
        static mach_task_self_: u32;
        static bootstrap_port: u32;
        fn bootstrap_look_up(bootstrap: u32, name: *const c_char, port: *mut u32) -> c_int;
        fn bootstrap_check_in(bootstrap: u32, name: *const c_char, port: *mut u32) -> c_int;
        fn task_for_pid(own: u32, process: c_int, task: *mut u32) -> c_int;
        fn task_name_for_pid(own: u32, process: c_int, task: *mut u32) -> c_int;
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
        fn IOServiceOpen(service: u32, task: u32, kind: u32, connection: *mut u32) -> c_int;
    }
}
