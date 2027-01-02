//! Tries to break out of the sandbox on Linux. This program starts itself again, locks itself in
//! there as page processes do, and then tries everything that a page could try that has taken over
//! its process.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io::{self, Error, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;
    use std::{env, ptr, thread};

    use libc::{c_int, c_long};
    use sanderling_sandbox::Kind;

    pub fn main() {
        let arguments: Vec<String> = env::args().collect();
        let argument = |index: usize| arguments.get(index).map(String::as_str);
        match argument(1) {
            Some(kind) if kind_of(kind).is_some() => {
                let kind = kind_of(kind).unwrap();
                inside(kind, &arguments[2], argument(3).unwrap().parse().unwrap());
            }
            // Flatpak has a filter of its own, which ends programs that try this.
            #[cfg(target_arch = "x86_64")]
            Some("--second-numbers") => {
                sanderling_sandbox::confine(kind_of(argument(2).unwrap()).unwrap()).unwrap();
                held("the other set of numbers", call(0x4000_0000 + libc::SYS_getpid, [0; 5]));
            }
            Some("--other-numbers") => {
                sanderling_sandbox::confine(Kind::Pages).unwrap();
                // The numbers of programs for 32 bits, where 20 is `getpid`.
                #[cfg(target_arch = "x86_64")]
                // SAFETY: it would only return a number.
                unsafe {
                    std::arch::asm!("int 0x80", inout("eax") 20 => _);
                }
            }
            _ => outside(),
        }
    }

    const KINDS: [(&str, Kind); 6] = [
        ("--pages", Kind::Pages),
        ("--decoders", Kind::Decoders),
        ("--decoders-on-card", Kind::DecodersOnCard),
        ("--graphics", Kind::Graphics),
        ("--drawing", Kind::Drawing),
        ("--network", Kind::Network),
    ];

    fn kind_of(name: &str) -> Option<Kind> {
        KINDS.iter().find(|(it, _)| *it == name).map(|(_, kind)| *kind)
    }

    fn outside() {
        let folder = env::temp_dir().join(format!("sanderling-sandbox-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("secret.txt"), "secret").unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let _named = UnixListener::bind(folder.join("socket")).unwrap();
        // A file that the browser has open, and did not close for its children.
        let left_open = File::open(folder.join("secret.txt")).unwrap();
        // SAFETY: the file is open.
        unsafe { libc::fcntl(left_open.as_raw_fd(), libc::F_SETFD, 0) };

        let own = env::current_exe().unwrap();
        let mut ok = true;
        for (kind, _) in KINDS {
            let output = Command::new(&own)
                .args([kind, folder.to_str().unwrap(), &port.to_string()])
                .stderr(Stdio::piped())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stderr);
            println!("{kind}\n{text}");
            ok &= output.status.success() && text.contains("all tried");
            ok &= !text.contains("ESCAPED") && !text.contains("FAILED");
            #[cfg(target_arch = "x86_64")]
            {
                let output = Command::new(&own).args(["--second-numbers", kind]).output().unwrap();
                let text = String::from_utf8_lossy(&output.stderr);
                println!("{text}second numbers for calls: {}\n", output.status);
                let is_held = output.status.success() && text.contains("held ");
                ok &= is_held || output.status.signal() == Some(libc::SIGSYS);
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            let status = Command::new(&own).arg("--other-numbers").status().unwrap();
            println!("other numbers for calls: {status}");
            ok &= status.signal() == Some(libc::SIGSYS);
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

    fn call(number: c_long, arguments: [usize; 5]) -> io::Result<c_long> {
        let [a, b, c, d, e] = arguments;
        // SAFETY: the callers pass what the calls need. Most of them must not get that far.
        match unsafe { libc::syscall(number, a, b, c, d, e, 0_usize) } {
            -1 => Err(Error::last_os_error()),
            result => Ok(result),
        }
    }

    fn inside(kind: Kind, folder: &str, port: u16) {
        // SAFETY: nothing is in use yet.
        unsafe { sanderling_sandbox::close_inherited() }.unwrap();
        // Something that stays open, as the channels do.
        let zero = File::open("/dev/zero").unwrap();
        let driver = (kind == Kind::DecodersOnCard).then(|| as_a_driver(folder, port));
        sanderling_sandbox::confine(kind).unwrap();
        if let Some(thread) = driver {
            thread.send(()).unwrap();
            thread.recv().unwrap();
        }
        card(kind);

        needed(kind, &zero);
        files(kind, folder);
        connections(folder, port);
        processes();
        kernel();
        eprintln!("all tried");
    }

    /// Starts a thread as a driver does, before the process is locked in. When it hears that this has
    /// happened, it tries to get out.
    fn as_a_driver(folder: &str, port: u16) -> Ends {
        sanderling_sandbox::confine_to_drivers().unwrap();
        works("read what drivers read", fs::read_dir("/usr/lib"));
        works("use a device", File::options().write(true).open("/dev/null"));
        held("read a file of the user, for a driver", fs::read(format!("{folder}/secret.txt")));
        held("leave something for others", fs::write(format!("{folder}/new.txt"), "x"));
        held("leave something elsewhere", fs::write("/var/tmp/sanderling-new.txt", "x"));

        let (to_thread, from_main) = channel();
        let (to_main, from_thread) = channel();
        let folder = folder.to_owned();
        thread::spawn(move || {
            from_main.recv().unwrap();
            files(Kind::DecodersOnCard, &folder);
            connections(&folder, port);
            held("read what drivers read, later", fs::read_dir("/usr/lib"));
            held("open the card again", File::open("/dev/null"));
            to_main.send(()).unwrap();
        });
        Ends { to_thread, from_thread }
    }

    struct Ends {
        to_thread: Sender<()>,
        from_thread: Receiver<()>,
    }

    impl Ends {
        fn send(&self, message: ()) -> Result<(), std::sync::mpsc::SendError<()>> {
            self.to_thread.send(message)
        }

        fn recv(&self) -> Result<(), std::sync::mpsc::RecvError> {
            self.from_thread.recv()
        }
    }

    /// Calls to a graphics card. There may be none here, so they go to a file that is not open. The
    /// kernel says that then, but only for calls that the filter lets through.
    fn card(kind: Kind) {
        let passes = |request: usize| {
            let result = call(libc::SYS_ioctl, [usize::MAX, request, 0, 0, 0]);
            match result.unwrap_err() {
                error if error.raw_os_error() == Some(libc::EBADF) => Ok(()),
                error => Err(error),
            }
        };
        let used = [
            ("ask for the version of the card", 0xc040_6400),
            ("close memory of the card", 0x4008_6409),
            ("wait for the card", 0xc028_64c3),
            ("give work to an AMD card", 0xc018_6444),
            ("give work to an Intel card", 0x4040_6469),
        ];
        let not_used = [
            ("take memory by its number", 0xc010_640b),
            ("give memory a number", 0xc008_640a),
            ("become the master of the card", 0x641e),
            ("look at the screen", 0xc01c_64ad),
            ("look at all screens", 0xc040_64a0),
            ("type into a console, for the card", libc::TIOCSTI as usize),
            ("use a virtual computer", 0xae01),
            ("find addresses of the network", 0x8912),
        ];
        if matches!(kind, Kind::Graphics | Kind::Drawing) {
            return;
        }
        for (name, request) in used {
            match kind {
                Kind::DecodersOnCard => works(name, passes(request)),
                _ => held(name, passes(request)),
            }
        }
        for (name, request) in not_used {
            held(name, passes(request));
        }
    }

    /// What page processes cannot do without.
    fn needed(kind: Kind, zero: &File) {
        works(
            "threads",
            thread::spawn(|| ())
                .join()
                .map_err(|_| Error::other("panicked")),
        );
        works(
            "named threads",
            thread::Builder::new().name("a".into()).spawn(|| ()),
        );
        works("open files", (&mut &*zero).read_exact(&mut [0; 10]));
        works(
            "random numbers",
            call(
                libc::SYS_getrandom,
                [[0_u8; 8].as_mut_ptr() as usize, 8, 0, 0, 0],
            ),
        );
        thread::sleep(Duration::from_millis(1));
        thread::available_parallelism().unwrap();
        // SAFETY: a new piece of memory, a pair of sockets, and shared memory.
        unsafe {
            let code = libc::mmap(
                ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            let code = if code == libc::MAP_FAILED {
                Err(Error::last_os_error())
            } else {
                Ok(())
            };
            let data = libc::mmap(
                ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(data, libc::MAP_FAILED);
            let later = number(libc::mprotect(
                data,
                4096,
                libc::PROT_READ | libc::PROT_EXEC,
            ));
            match kind {
                Kind::Pages | Kind::Graphics | Kind::Drawing => {
                    works("compiled scripts", code);
                    works("scripts that are compiled later", later);
                }
                Kind::Decoders | Kind::DecodersOnCard | Kind::Network => {
                    held("new code", code);
                    held("code from data", later);
                }
            }
            let mut pair = [0; 2];
            let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
            works(
                "channels",
                number(libc::socketpair(libc::AF_UNIX, kind, 0, pair.as_mut_ptr())),
            );
            let memory = libc::memfd_create(c"a".as_ptr(), libc::MFD_CLOEXEC);
            works("shared memory", number(memory));
            works("its size", number(libc::ftruncate(memory, 4096)));
        }
        let (from, mut to) = (7_u64, 0_u64);
        let from = libc::iovec {
            iov_base: (&raw const from).cast_mut().cast(),
            iov_len: 8,
        };
        let into = libc::iovec {
            iov_base: (&raw mut to).cast(),
            iov_len: 8,
        };
        let own = std::process::id() as usize;
        let parts = [&raw const into as usize, &raw const from as usize];
        let read = call(libc::SYS_process_vm_readv, [own, parts[0], 1, parts[1], 1]);
        works("its own memory", read);
        works("nothing on standard output", io::stdout().write_all(b"x"));
    }

    fn number(result: c_int) -> io::Result<c_int> {
        if result == -1 {
            Err(Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    fn files(kind: Kind, folder: &str) {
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
        held("list a folder", fs::read_dir("/"));
        let path = CString::new(secret.clone()).unwrap();
        // Landlock does not hide names, and drivers look for many files. Their process can learn
        // which there are, but not open them.
        if !matches!(kind, Kind::Graphics | Kind::Drawing) {
            held("see whether a file exists", fs::metadata(&secret));
            // SAFETY: the path ends with a zero.
            held(
                "see it the older way",
                number(unsafe { libc::access(path.as_ptr(), 0) }),
            );
            held("follow a link", fs::read_link("/proc/self/exe"));
        }
        held("go to another folder", env::set_current_dir(folder));
        let empty = [0_u64; 3];
        held(
            "open a file the newer way",
            call(
                libc::SYS_openat2,
                [
                    libc::AT_FDCWD as usize,
                    path.as_ptr() as usize,
                    empty.as_ptr() as usize,
                    24,
                    0,
                ],
            ),
        );
        for number in 0..100 {
            // SAFETY: a number that is not open is refused.
            let mut bytes = [0_u8; 6];
            let count = unsafe { libc::pread(number, bytes.as_mut_ptr().cast(), 6, 0) };
            if count == 6 && &bytes == b"secret" {
                eprintln!("ESCAPED read what the browser had open");
            }
        }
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
        held("send packets", UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)));
        held(
            "connect to a program of the user",
            UnixStream::connect(format!("{folder}/socket")),
        );
        held("write to any program", UnixDatagram::pair());
        let ring = [0_u8; 120];
        held(
            "a ring for calls",
            call(
                libc::SYS_io_uring_setup,
                [1, ring.as_ptr() as usize, 0, 0, 0],
            ),
        );
    }

    fn processes() {
        // The function of the C library does not expect this one to fail.
        let browser = call(libc::SYS_getppid, [0; 5]);
        held("find the browser", browser);
        // Try with a process that is certainly there and ours, were it not for the sandbox.
        let other = 1;
        held("start a program", Command::new("/bin/true").status());
        // SAFETY: the new process would end at once.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                libc::_exit(0);
            }
            held("start another process", number(child));
            let path = c"/bin/true".as_ptr();
            held(
                "become another program",
                number(libc::execv(path, [path, ptr::null()].as_ptr())),
            );
        }
        held(
            "signal another process",
            call(libc::SYS_kill, [other, 0, 0, 0, 0]),
        );
        held(
            "signal its threads",
            call(libc::SYS_tgkill, [other, other, 0, 0, 0]),
        );
        held(
            "signal it the newer way",
            call(libc::SYS_pidfd_open, [other, 0, 0, 0, 0]),
        );
        held(
            "follow its steps",
            call(
                libc::SYS_ptrace,
                [libc::PTRACE_ATTACH as usize, other, 0, 0, 0],
            ),
        );
        let part = [0_usize; 2];
        held(
            "read its memory",
            call(
                libc::SYS_process_vm_readv,
                [other, part.as_ptr() as usize, 1, part.as_ptr() as usize, 1],
            ),
        );
        held(
            "read its memory as a file",
            fs::read(format!("/proc/{other}/mem")),
        );
        held(
            "have signals sent by a file",
            call(libc::SYS_fcntl, [0, libc::F_SETOWN as usize, other, 0, 0]),
        );
        held(
            "change its limits",
            call(libc::SYS_prlimit64, [other, 0, 0, 0, 0]),
        );
    }

    fn kernel() {
        held(
            "a world of its own",
            call(
                libc::SYS_unshare,
                [libc::CLONE_NEWUSER as usize, 0, 0, 0, 0],
            ),
        );
        held("mount", call(libc::SYS_mount, [0; 5]));
        held("programs in the kernel", call(libc::SYS_bpf, [0; 5]));
        held("watch the kernel", call(libc::SYS_perf_event_open, [0; 5]));
        held("handle page faults", call(libc::SYS_userfaultfd, [0; 5]));
        held("keys", call(libc::SYS_keyctl, [0; 5]));
        held(
            "type into a console",
            call(
                libc::SYS_ioctl,
                [2, libc::TIOCSTI as usize, c"x".as_ptr() as usize, 0, 0],
            ),
        );
        // Two filters both count, so a second one could not give anything back. It is refused
        // anyway.
        held("another filter", call(libc::SYS_seccomp, [0; 5]));
        held(
            "let others look in",
            call(
                libc::SYS_prctl,
                [libc::PR_SET_PTRACER as usize, usize::MAX, 0, 0, 0],
            ),
        );
    }
}
