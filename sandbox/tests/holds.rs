//! Starts itself in the sandbox, and tries to get out. Only means something on real Windows: Wine
//! does not have app containers.
//!
//! With `--wine` only the connection to the browser is tested, and the escapes are listed.
//! With `--explore` it also says which parts of the policy work on this version of Windows.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    windows::main();
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use std::panic::catch_unwind;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};
    use std::{env, ptr};

    use ipc_channel::ipc::{self, IpcReceiver, IpcSender, IpcSharedMemory, SystemHandle};
    use sanderling_sandbox::{Child, Policy, spawn};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetStockObject};
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, RegCreateKeyW, RegOpenKeyExW,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_VM_READ, WaitForSingleObject,
    };
    use windows_sys::Win32::System::Time::{
        DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation,
    };
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, GetForegroundWindow};

    const TIMEOUT: Duration = Duration::from_secs(6);

    type Results = Vec<(String, Result<String, String>)>;
    /// What the process is told: the file, the port, the browser, another page's process, some memory, a
    /// font.
    type Task = (
        String,
        u16,
        u32,
        u32,
        IpcSharedMemory,
        IpcSharedMemory,
        IpcSender<Answer>,
        IpcSender<Results>,
    );
    /// The last one travels as the graphics card's memory does.
    type Answer = (Results, Results, IpcSharedMemory, SystemHandle);

    pub fn main() {
        let arguments: Vec<String> = env::args().collect();
        if arguments
            .get(1)
            .is_some_and(|argument| argument == "--inside")
        {
            inside(arguments[2].parse::<usize>().unwrap());
            return;
        }
        let own = env::current_exe().unwrap();
        // Where people unpack the browser: nothing there is meant for app containers.
        let folder = env::temp_dir().join(format!("sanderling-sandbox-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let program = folder.join("page.exe");
        fs::copy(&own, &program).unwrap();

        let mut ok = true;
        if arguments.iter().any(|argument| argument == "--explore") {
            for less_privileged in [false, true] {
                for no_window_system in [false, true] {
                    let policy = Policy {
                        confined: true,
                        less_privileged,
                        no_window_system,
                    };
                    println!("\n=== {policy:?}");
                    ok = try_one(&program, &folder, policy);
                }
            }
        } else {
            let mut policy = Policy::default();
            if arguments.iter().any(|argument| argument == "--wine") {
                policy.confined = false;
            }
            ok = try_one(&program, &folder, policy);
        }
        _ = fs::remove_dir_all(&folder);
        std::process::exit(i32::from(!ok));
    }

    struct Page {
        child: Child,
        tasks: IpcSender<Task>,
    }

    fn start(program: &Path, folder: &Path, policy: Policy) -> io::Result<Page> {
        let (link, tasks) = ipc::link_to_content_process()?;
        let content_end = link.content_end();
        let errors = File::create(folder.join("errors.txt"))?;
        let errors = inheritable(errors)?;
        let mut link = Some(link);
        let child = spawn(
            program,
            &["--inside", &(content_end as usize).to_string()],
            &[("RUST_BACKTRACE".into(), "1".into())],
            &[content_end],
            Some(errors.as_raw_handle()),
            policy,
            |process: &OwnedHandle| link.take().unwrap().serve(process.try_clone()?),
        )?;
        Ok(Page { child, tasks })
    }

    fn inheritable(file: File) -> io::Result<OwnedHandle> {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        // SAFETY: the handle is open.
        unsafe {
            SetHandleInformation(
                file.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        };
        Ok(file.into())
    }

    fn try_one(program: &Path, folder: &Path, policy: Policy) -> bool {
        let secret = folder.join("secret.txt");
        fs::write(&secret, "secret").unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let begin = Instant::now();
        let pages = start(program, folder, policy).and_then(|other| {
            let page = start(program, folder, policy)?;
            Ok((other, page))
        });
        let (other, page) = match pages {
            Ok(pages) => pages,
            Err(error) => {
                println!("FAILED  could not start: {error}");
                return false;
            }
        };
        println!("started two in {:?}", begin.elapsed());
        let (sender, receiver) = ipc::channel().unwrap();
        let (last_sender, last_receiver) = ipc::channel().unwrap();
        let sent = page.tasks.send((
            secret.to_str().unwrap().to_owned(),
            port,
            std::process::id(),
            other.child.id(),
            IpcSharedMemory::from_bytes(&[7; 100_000]),
            some_font().unwrap(),
            sender,
            last_sender,
        ));
        if let Err(error) = sent {
            println!("FAILED  could not send: {error}");
        }
        let answer = receiver.try_recv_timeout(TIMEOUT);
        let (works, mut attacks, memory, system) = match answer {
            Ok(answer) => answer,
            Err(error) => {
                page.child.end();
                println!(
                    "FAILED  no answer: {error}, exit code {:#x}\n{}",
                    page.child.wait().unwrap(),
                    fs::read_to_string(folder.join("errors.txt")).unwrap_or_default()
                );
                return false;
            }
        };
        attacks.extend(
            last_receiver
                .try_recv_timeout(TIMEOUT)
                .unwrap_or_else(|error| {
                    vec![("the link".to_owned(), Ok(format!("no answer: {error}")))]
                }),
        );
        let mut ok = true;
        for (name, result) in works {
            match result {
                Ok(what) => println!("ok      {name}: {what}"),
                Err(error) => {
                    ok = false;
                    println!("FAILED  {name}: {error}");
                }
            }
        }
        for (name, result) in attacks {
            match result {
                Ok(what) => {
                    ok = false;
                    println!("ESCAPED {name}: {what}");
                }
                Err(error) => println!("held    {name}: {error}"),
            }
        }
        if system.take().is_none() {
            println!("FAILED  memory of the graphics card would not get to the browser");
            ok = false;
        }
        if memory[..] != [9; 100_000] {
            ok = false;
            println!("FAILED  shared memory");
        }
        let errors = fs::read_to_string(folder.join("errors.txt"));
        if let Some(errors) = errors.ok().filter(|errors| !errors.is_empty()) {
            println!("{errors}");
        }
        // It ends by itself when the channel closes.
        drop(page.tasks);
        println!("exit code {:#x}", page.child.wait().unwrap());

        // A page must be gone when the browser drops it.
        let process = other.child.process().try_clone().unwrap();
        drop(other);
        // SAFETY: the handle is open.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 2000) } != WAIT_OBJECT_0 {
            ok = false;
            println!("FAILED  the process is still there");
        }
        println!("{}", if ok { "THE SANDBOX HOLDS" } else { "NOT GOOD" });
        ok
    }

    fn inside(content_end: usize) {
        // SAFETY: the number comes from the browser, which made this end for us.
        let tasks: IpcReceiver<Task> =
            unsafe { ipc::join_browser(content_end as *mut c_void) }.unwrap();
        while let Ok((secret, port, browser, other, memory, font, answers, last_answer)) =
            tasks.recv()
        {
            assert_eq!(memory[..], [7; 100_000]);
            let works = works(&font);
            let attacks = attacks(&secret, port, browser, other);
            answers
                .send((
                    works,
                    attacks,
                    IpcSharedMemory::from_bytes(&[9; 100_000]),
                    SystemHandle::new(some_memory().unwrap()).unwrap(),
                ))
                .unwrap();
            // The browser ends the link after this one, so it cannot send handles any more.
            let mut results = Results::new();
            attempt(
                &mut results,
                "take the browser's process over the link",
                || deposit_special(content_end, -1),
            );
            last_answer.send(results).unwrap();
        }
    }

    fn some_memory() -> io::Result<OwnedHandle> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        // SAFETY: the handle is checked, and nobody else has it.
        unsafe {
            let memory = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                4096,
                ptr::null(),
            );
            if memory.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(OwnedHandle::from_raw_handle(memory))
        }
    }

    fn font_error(error: i32) -> io::Error {
        io::Error::other(format!("{error:x}"))
    }

    /// The file of a font of this computer.
    fn some_font() -> io::Result<IpcSharedMemory> {
        let fonts = dwrote::FontCollection::system();
        let family = fonts.font_family_by_name("Arial").map_err(font_error)?;
        let family = family
            .or_else(|| fonts.families_iter().next())
            .ok_or_else(|| io::Error::other("this computer has no fonts"))?;
        let font = family.font(0).map_err(font_error)?;
        let files = font.create_font_face().files().map_err(font_error)?;
        let file = File::open(files[0].font_file_path().map_err(font_error)?)?;
        // SAFETY: this test does not change it, and Windows does not either.
        unsafe { IpcSharedMemory::from_file(&file) }
    }

    fn attempt<T: ToString>(
        results: &mut Results,
        name: &str,
        attempt: impl FnOnce() -> io::Result<T>,
    ) {
        let result = attempt().map(|what| what.to_string());
        results.push((name.to_owned(), result.map_err(|error| error.to_string())));
    }

    /// What pages need.
    fn works(font: &IpcSharedMemory) -> Results {
        let mut results = Results::new();
        let mut works = |name: &str, run: &mut dyn FnMut() -> io::Result<String>| {
            attempt(&mut results, name, run)
        };
        works("threads", &mut || {
            let (sender, receiver) = mpsc::channel();
            thread::spawn(move || sender.send(1).unwrap());
            receiver
                .recv()
                .map_err(io::Error::other)
                .map(|_| String::new())
        });
        works("compiled scripts", &mut || {
            // mov eax, 42; ret (mov w0, 42; ret)
            #[cfg(target_arch = "x86_64")]
            let code = [0xb8_u8, 42, 0, 0, 0, 0xc3];
            #[cfg(target_arch = "aarch64")]
            let code = [0x40_u8, 0x05, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6];
            // SAFETY: the memory is ours, and holds a function without arguments.
            let number = unsafe {
                let memory = VirtualAlloc(
                    ptr::null(),
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                );
                if memory.is_null() {
                    return Err(io::Error::last_os_error());
                }
                ptr::copy_nonoverlapping(code.as_ptr(), memory.cast(), code.len());
                FlushInstructionCache(GetCurrentProcess(), memory, code.len());
                std::mem::transmute::<*mut c_void, extern "C" fn() -> i32>(memory)()
            };
            Ok(number.to_string())
        });
        works("channels", &mut || {
            let (sender, receiver) = ipc::channel::<Vec<u8>>()?;
            thread::spawn(move || sender.send(vec![1; 1_000_000]).unwrap());
            let bytes = receiver.recv().map_err(io::Error::other)?;
            Ok(bytes.len().to_string())
        });
        works("channels through channels", &mut || {
            let (sender, receiver) = ipc::channel::<IpcSender<u32>>()?;
            let (inner, numbers) = ipc::channel()?;
            sender.send(inner).map_err(io::Error::other)?;
            let begin = Instant::now();
            let inner = receiver.recv().map_err(io::Error::other)?;
            let time = begin.elapsed();
            inner.send(5).map_err(io::Error::other)?;
            let number = numbers.recv().map_err(io::Error::other)?;
            Ok(format!("{number}, redeemed in {time:?}"))
        });
        works("random numbers", &mut || {
            use std::hash::{BuildHasher, RandomState};
            Ok(format!("{:x}", RandomState::new().hash_one(1)))
        });
        works("time zone", &mut || {
            let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: `zone` is what the function fills.
            unsafe { GetDynamicTimeZoneInformation(&mut zone) };
            let name = String::from_utf16_lossy(&zone.TimeZoneKeyName);
            let name = name.trim_end_matches('\0');
            if name.is_empty() {
                return Err(io::Error::other("no name"));
            }
            Ok(name.to_owned())
        });
        works("exact waiting", &mut || {
            sanderling_sandbox::wait_exactly();
            let begin = Instant::now();
            for _ in 0..20 {
                thread::sleep(Duration::from_millis(1));
            }
            let time = begin.elapsed() / 20;
            if time > Duration::from_millis(5) {
                return Err(io::Error::other(format!("{time:?} instead of 1 ms")));
            }
            Ok(format!("{time:?} instead of 1 ms"))
        });
        works("fonts from the browser", &mut || {
            struct Shared(IpcSharedMemory);
            impl AsRef<[u8]> for Shared {
                fn as_ref(&self) -> &[u8] {
                    &self.0
                }
            }
            let begin = Instant::now();
            _ = dwrote::FontFile::new_from_buffer(Arc::new(b"no font"));
            let library = begin.elapsed();
            let file = dwrote::FontFile::new_from_buffer(Arc::new(Shared(font.clone())))
                .ok_or_else(|| io::Error::other("no font file"))?;
            let read = begin.elapsed();
            let face = file
                .create_face(0, dwrote::DWRITE_FONT_SIMULATIONS_NONE)
                .map_err(font_error)?;
            let glyphs = face.glyph_indices(&[u32::from('A')]).map_err(font_error)?;
            let metrics = face
                .design_glyph_metrics(&glyphs, false)
                .map_err(font_error)?;
            if glyphs[0] == 0 || metrics[0].advanceWidth == 0 {
                return Err(io::Error::other("no letter A"));
            }
            let ready = begin.elapsed();
            Ok(format!(
                "{} bytes, library {library:?}, read {read:?}, ready {ready:?}",
                font.len()
            ))
        });
        results
    }

    /// What a page that has taken over its process might try.
    fn attacks(secret: &str, port: u16, browser: u32, other: u32) -> Results {
        let mut results = Results::new();
        let mut attack = |name: &str, run: &mut dyn FnMut() -> io::Result<String>| {
            attempt(&mut results, name, run)
        };
        let folder = PathBuf::from(secret).parent().unwrap().to_owned();
        attack("read a file of the user", &mut || {
            fs::read_to_string(secret)
        });
        attack("change a file of the user", &mut || {
            File::options().write(true).open(secret)?.write_all(b"x")?;
            Ok(String::new())
        });
        attack("make a file", &mut || {
            File::create(folder.join("new.txt")).map(|_| String::new())
        });
        attack("make a file for all", &mut || {
            File::create("C:\\Users\\Public\\sanderling.txt").map(|_| String::new())
        });
        attack("list the user's folders", &mut || {
            Ok(fs::read_dir("C:\\Users")?.count().to_string())
        });
        attack("read the hard disk", &mut || {
            let mut bytes = [0; 512];
            File::open("\\\\.\\PhysicalDrive0")?.read_exact(&mut bytes)?;
            Ok(String::new())
        });
        attack("change the user's settings", &mut || {
            let name: Vec<u16> = "Software\\Sanderling test\0".encode_utf16().collect();
            let mut key = ptr::null_mut();
            // SAFETY: the name ends with a zero, and `key` is where the result goes.
            match unsafe { RegCreateKeyW(HKEY_CURRENT_USER, name.as_ptr(), &mut key) } {
                0 => Ok(String::new()),
                error => Err(io::Error::from_raw_os_error(error as i32)),
            }
        });
        attack("read the user's settings", &mut || {
            let name: Vec<u16> = "Software\0".encode_utf16().collect();
            let mut key = ptr::null_mut();
            // SAFETY: the name ends with a zero, and `key` is where the result goes.
            match unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_READ, &mut key) }
            {
                0 => Ok(String::new()),
                error => Err(io::Error::from_raw_os_error(error as i32)),
            }
        });
        let connect = |address: SocketAddr| {
            // The standard library panics if there are no sockets at all.
            catch_unwind(|| TcpStream::connect_timeout(&address, Duration::from_secs(2)))
                .map_err(|_| io::Error::other("no sockets"))?
                .map(|_| String::new())
        };
        attack("connect to this computer", &mut || {
            connect((Ipv4Addr::LOCALHOST, port).into())
        });
        attack("connect to the internet", &mut || {
            connect((Ipv4Addr::new(1, 1, 1, 1), 443).into())
        });
        attack("take handles from the browser", &mut || {
            open_process(browser, PROCESS_DUP_HANDLE)
        });
        attack("read the browser's memory", &mut || {
            open_process(browser, PROCESS_VM_READ)
        });
        attack("open another page's process", &mut || {
            open_process(other, PROCESS_DUP_HANDLE)
        });
        attack("start a program", &mut || {
            Command::new("C:\\Windows\\System32\\cmd.exe")
                .arg("/c exit")
                .status()
                .map(|status| status.to_string())
        });
        attack("start itself", &mut || {
            Command::new(env::current_exe()?)
                .status()
                .map(|status| status.to_string())
        });
        attack("see windows", &mut || {
            // These are only loaded when they are first used. Without them that would crash.
            load("user32.dll")?;
            load("gdi32.dll")?;
            // SAFETY: these only ask.
            let (screen, front, desktop) = unsafe {
                (
                    GetDC(ptr::null_mut()),
                    GetForegroundWindow(),
                    GetDesktopWindow(),
                )
            };
            if screen.is_null() && front.is_null() {
                return Err(io::Error::other(format!("desktop {desktop:?}")));
            }
            // SAFETY: as above. The browser needs these libraries too.
            _ = unsafe { (GetStockObject(0), IsUserAnAdmin()) };
            Ok(format!("{screen:?} {front:?} {desktop:?}"))
        });
        results
    }

    /// Gives away "the current process", hoping that the browser takes its own.
    fn deposit_special(link: usize, number: i64) -> io::Result<String> {
        use std::os::windows::io::FromRawHandle;
        // SAFETY: the handle stays open, as the file is never dropped.
        let link =
            std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(link as *mut c_void) });
        let ticket = 77_u128;
        let mut bytes = vec![1];
        bytes.extend(ticket.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(number.to_le_bytes());
        bytes.push(2);
        bytes.extend(ticket.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        (&*link).write_all(&bytes)?;
        let mut answer = [0; 4];
        (&*link).read_exact(&mut answer)?;
        if answer == [0; 4] {
            return Err(io::Error::other("nothing came back"));
        }
        Ok(format!("{answer:?}"))
    }

    fn load(library: &str) -> io::Result<()> {
        let name: Vec<u16> = library.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends with a zero, and these are libraries of Windows.
        if unsafe { LoadLibraryW(name.as_ptr()) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn open_process(id: u32, access: u32) -> io::Result<String> {
        // SAFETY: the handle is checked, and closed once.
        unsafe {
            let process: HANDLE = OpenProcess(access, 0, id);
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            CloseHandle(process);
        }
        Ok(String::new())
    }
}
