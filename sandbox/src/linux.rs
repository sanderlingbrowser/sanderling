//! What holds a page process on Linux. It gives up its rights itself, before it knows anything about
//! a page. None of this needs an administrator, a helper program or user namespaces, which some
//! systems refuse.

use std::fs::{self, File};
use std::mem::offset_of;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::{env, io};
use std::ptr;

use libc::{c_int, c_long, sock_filter, sock_fprog};

/// What a process is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Has a JavaScript engine, which makes machine code.
    Pages,
    /// Has the decoders of the system, which it has loaded before. It cannot make any code run that
    /// was not there from the start.
    Decoders,
    /// The same, with a graphics card that it opened before, see [`confine_to_drivers`]. It can
    /// also give the card work. What the driver's own calls let through is up to the driver: that
    /// one program cannot read the memory of another there is its promise, not ours.
    DecodersOnCard,
    /// Has the driver of the graphics card. That is many files, which it opens when it needs them,
    /// and it makes machine code.
    Graphics,
    /// Has the driver as well, and draws whole pages with OpenGL.
    Drawing,
    /// Reads what servers send, from connections that it is given. It cannot open any itself, and
    /// makes no machine code.
    Network,
}

/// Where drivers are, with what they read about the computer. There is nothing of the user in it.
const DRIVERS: &[&str] = &[
    "/usr",
    "/lib",
    "/lib32",
    "/lib64",
    "/opt",
    "/app",
    "/gnu/store",
    "/nix/store",
    "/run/opengl-driver",
    "/run/host/usr",
    "/etc/alternatives",
    "/etc/drirc",
    "/etc/glvnd",
    "/etc/ld.so.cache",
    "/etc/nvidia",
    "/etc/vulkan",
    "/dev/random",
    "/dev/urandom",
    "/proc/cpuinfo",
    "/proc/devices",
    "/proc/driver",
    "/proc/meminfo",
    "/proc/modules",
    "/proc/self",
    "/proc/sys/vm",
    "/proc/version",
    "/sys",
];

/// The user can have put drivers elsewhere, and says so in these. They are lists.
const DRIVER_VARIABLES: &[&str] = &[
    "LD_LIBRARY_PATH",
    "LIBVA_DRIVERS_PATH",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_LAYER_PATH",
];

/// Locks this process in for good. It keeps what it has open, and otherwise cannot open files,
/// connect to anything, start programs, or reach other processes.
///
/// Call this while there is only one thread: the others would keep a part of their rights. The only
/// exception is [`Kind::DecodersOnCard`].
pub fn confine(kind: Kind) -> io::Result<()> {
    // Nothing that is started from here could get more rights, such as with sudo. The other two
    // need this.
    // SAFETY: only numbers are passed.
    check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
    // The filter below already refuses everything that this does. It is there in case that the
    // filter has a hole. Systems from before 2021 do not have it.
    shut_out_files_if_possible(kind)?;
    // There is nothing without it. Only very old or very small systems do not have it.
    filter_calls(kind).map_err(|error| io::Error::other(format!("seccomp: {error}")))
}

/// A first step for a process that has to start a driver before [`confine`]. Afterwards, this thread
/// and those that it starts can only read what drivers read, and talk to graphics cards. Drivers
/// start threads that `confine` no longer reaches with Landlock, only with the filter for calls.
/// These keep what is set here. It also keeps the driver from leaving compiled shaders in the
/// user's folder, where the process with WebGL could find them.
///
/// Does nothing before Linux 5.13, which has no Landlock.
pub fn confine_to_drivers() -> io::Result<()> {
    // SAFETY: only numbers are passed.
    check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
    // For files, it needs the same as the process with WebGL.
    shut_out_files_if_possible(Kind::Graphics)
}

/// Closes what the browser had open when it started this process, except for the error output.
/// Programs that the browser uses do not always see to that.
///
/// # Safety
///
/// Nothing in this process may use an open file yet.
pub unsafe fn close_inherited() -> io::Result<()> {
    // SAFETY: the caller promises that nobody uses them. The path ends with a zero.
    unsafe {
        let nothing = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        check(nothing.into())?;
        for standard in [libc::STDIN_FILENO, libc::STDOUT_FILENO] {
            check(libc::dup2(nothing, standard).into())?;
        }
        let first = libc::STDERR_FILENO + 1;
        if libc::syscall(libc::SYS_close_range, first, c_int::MAX, 0) != 0 {
            // Before Linux 5.9.
            let mut limit: libc::rlimit = std::mem::zeroed();
            check(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit).into())?;
            for file in first..limit.rlim_cur.min(65_536) as c_int {
                libc::close(file);
            }
        }
    }
    Ok(())
}

fn check(result: c_long) -> io::Result<c_long> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        result => Ok(result),
    }
}

/// `struct landlock_ruleset_attr`
#[repr(C)]
#[derive(Default)]
struct Rules {
    files: u64,
    network: u64,
    scopes: u64,
}

/// `struct landlock_path_beneath_attr`
#[repr(C, packed)]
struct Beneath {
    rights: u64,
    file: c_int,
}

const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_FOLDER: u64 = 1 << 3;
/// Calls to a device that only it understands.
const TALK_TO_DEVICE: u64 = 1 << 15;

/// Makes an exception for a file, or for a folder with all in it. What is not there needs none.
fn let_in(rules: c_int, path: &Path, rights: u64) -> io::Result<()> {
    const PATH_BENEATH: c_int = 1;
    let mut options = File::options();
    let Ok(file) = options.read(true).custom_flags(libc::O_PATH).open(path) else {
        return Ok(());
    };
    // Others are refused for a file.
    let is_folder = file.metadata()?.is_dir();
    let rule = Beneath {
        rights: if is_folder { rights } else { rights & !READ_FOLDER },
        file: file.as_raw_fd(),
    };
    // SAFETY: the structure is as this call wants it.
    check(unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            rules,
            PATH_BENEATH,
            &raw const rule,
            0,
        )
    })?;
    Ok(())
}

fn let_in_drivers(rules: c_int, known_rights: u64) -> io::Result<()> {
    for path in DRIVERS {
        let_in(rules, Path::new(path), READ_FILE | READ_FOLDER)?;
    }
    for variable in DRIVER_VARIABLES {
        for path in env::split_paths(&env::var_os(variable).unwrap_or_default()) {
            // A file there names a driver that lies beside it.
            let folder = if path.is_file() { path.parent() } else { Some(&*path) };
            if let Some(folder) = folder.filter(|folder| folder.components().count() > 2) {
                let_in(rules, folder, READ_FILE | READ_FOLDER)?;
            }
        }
    }
    let device = (READ_FILE | WRITE_FILE | READ_FOLDER | TALK_TO_DEVICE) & known_rights;
    let_in(rules, Path::new("/dev/dri"), device)?;
    let_in(rules, Path::new("/dev/null"), device)?;
    for entry in fs::read_dir("/dev")?.flatten() {
        if entry.file_name().as_encoded_bytes().starts_with(b"nvidia") {
            let_in(rules, &entry.path(), device)?;
        }
    }
    Ok(())
}

fn shut_out_files_if_possible(kind: Kind) -> io::Result<()> {
    match shut_out_files(kind) {
        Err(error) if !matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) => {
            Err(io::Error::other(format!("Landlock: {error}")))
        }
        _ => Ok(()),
    }
}

/// Refuses all that Landlock knows how to refuse. There are only exceptions for drivers.
fn shut_out_files(kind: Kind) -> io::Result<()> {
    const ASK_VERSION: u32 = 1;
    // SAFETY: with this flag there are no other arguments.
    let version = check(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            ptr::null::<Rules>(),
            0_usize,
            ASK_VERSION,
        )
    })?;
    // The first version knew 13 rights. The next ones added moving, truncating and devices.
    let rights = match version {
        1 => 13,
        2 => 14,
        3 | 4 => 15,
        _ => 16,
    };
    let rules = Rules {
        files: (1 << rights) - 1,
        // Listening and connecting.
        network: if version >= 4 { 0b11 } else { 0 },
        // Sockets with a name of their own, and signals.
        scopes: if version >= 6 { 0b11 } else { 0 },
    };
    // Older systems refuse a longer structure only if it has something in the part that they do not
    // know.
    // SAFETY: the structure has the size that is given.
    unsafe {
        let rules = check(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const rules,
            size_of::<Rules>(),
            0,
        ))?;
        if matches!(kind, Kind::Graphics | Kind::Drawing) {
            let_in_drivers(rules as c_int, (1 << rights) - 1)?;
        }
        let result = check(libc::syscall(libc::SYS_landlock_restrict_self, rules, 0));
        libc::close(rules as c_int);
        result?;
    }
    Ok(())
}

#[cfg(target_arch = "x86_64")]
const ARCHITECTURE: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const ARCHITECTURE: u32 = 0xc000_00b7;

const TIOCLINUX: u32 = 0x541c;

/// Calls that only concern what the process already has. The frequent ones come first.
const ALLOWED: &[c_long] = &[
    libc::SYS_futex,
    libc::SYS_sched_yield,
    libc::SYS_madvise,
    libc::SYS_sendmsg,
    libc::SYS_recvmsg,
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mprotect,
    libc::SYS_close,
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_epoll_pwait,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_create1,
    libc::SYS_ppoll,
    libc::SYS_eventfd2,
    libc::SYS_getrandom,
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    libc::SYS_restart_syscall,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sigaltstack,
    libc::SYS_gettid,
    libc::SYS_getpid,
    libc::SYS_fstat,
    libc::SYS_dup,
    libc::SYS_lseek,
    libc::SYS_pread64,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_sendto,
    libc::SYS_recvfrom,
    libc::SYS_getsockopt,
    libc::SYS_setsockopt,
    libc::SYS_shutdown,
    libc::SYS_memfd_create,
    libc::SYS_ftruncate,
    libc::SYS_mremap,
    libc::SYS_brk,
    libc::SYS_sched_getaffinity,
    libc::SYS_getcpu,
    libc::SYS_getrusage,
    libc::SYS_membarrier,
    libc::SYS_set_robust_list,
    libc::SYS_rseq,
    libc::SYS_exit,
    libc::SYS_exit_group,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_wait,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_poll,
];

/// What the driver of a graphics card needs as well. Which files it can open is up to Landlock.
const ALLOWED_FOR_DRIVERS: &[c_long] = &[
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_readlinkat,
    libc::SYS_getdents64,
    libc::SYS_statfs,
    libc::SYS_fstatfs,
    libc::SYS_getcwd,
    libc::SYS_uname,
    libc::SYS_sysinfo,
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
    libc::SYS_mlock,
    libc::SYS_munlock,
    libc::SYS_mincore,
    libc::SYS_msync,
    libc::SYS_get_mempolicy,
    libc::SYS_sched_getparam,
    libc::SYS_sched_getscheduler,
    libc::SYS_sched_get_priority_max,
    libc::SYS_sched_get_priority_min,
    libc::SYS_getpriority,
    libc::SYS_getitimer,
    libc::SYS_times,
    libc::SYS_dup3,
    libc::SYS_pipe2,
    libc::SYS_timerfd_create,
    libc::SYS_timerfd_settime,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_stat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lstat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_access,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_readlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_dup2,
];

/// The letter of all calls to graphics cards, `DRM_IOCTL_BASE`.
const CARD: u32 = (b'd' as u32) << 8;
/// Those that each driver has for itself: they make room on the card, map it and start work.
const CARD_DRIVER: std::ops::Range<u32> = 0x40..0xa0;
/// Those that all drivers have in common, as far as decoding needs them: the version, closing a
/// piece of the card's memory, asking what it can do, memory as an open file, and waiting for work
/// that has been started. Left out are above all those that take memory by its number, which others
/// can guess, and those for the screen.
const CARD_COMMON: &[u32] = &[
    0x00, 0x09, 0x0c, 0x2d, 0x2e, 0xbf, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xca, 0xcb, 0xcc, 0xcd,
];

/// Builds the program that the kernel runs for each call.
struct Filter(Vec<sock_filter>);

impl Filter {
    fn add(&mut self, code: u32, value: u32, if_true: u8, if_false: u8) {
        self.0.push(sock_filter {
            code: code as u16,
            jt: if_true,
            jf: if_false,
            k: value,
        });
    }

    fn load(&mut self, offset: usize) {
        self.add(
            libc::BPF_LD | libc::BPF_W | libc::BPF_ABS,
            offset as u32,
            0,
            0,
        );
    }

    /// Loads the lower half of an argument, which is all of a number.
    fn load_argument(&mut self, index: usize) {
        self.load(offset_of!(libc::seccomp_data, args) + 8 * index);
    }

    /// Skips the next `count` steps unless the loaded value is `value`.
    fn unless_equal_skip(&mut self, value: u32, count: u8) {
        self.add(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, value, 0, count);
    }

    fn mask(&mut self, bits: u32) {
        self.add(libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, bits, 0, 0);
    }

    fn answer(&mut self, answer: u32) {
        self.add(libc::BPF_RET | libc::BPF_K, answer, 0, 0);
    }

    fn refuse(&mut self, error: c_int) {
        self.answer(libc::SECCOMP_RET_ERRNO | error as u32);
    }

    /// The call `number` is answered by the steps in `steps`, which must end with an answer.
    fn call(&mut self, number: c_long, steps: impl FnOnce(&mut Self)) {
        let mut inner = Self(Vec::new());
        steps(&mut inner);
        let count = u8::try_from(inner.0.len()).expect("a few steps");
        self.unless_equal_skip(number as u32, count);
        self.0.append(&mut inner.0);
    }

    /// Allows the loaded value if it is one of `values`, and refuses all others.
    fn only(&mut self, values: &[u32], error: c_int) {
        for value in values {
            self.unless_equal_skip(*value, 1);
            self.answer(libc::SECCOMP_RET_ALLOW);
        }
        self.refuse(error);
    }
}

fn filter(kind: Kind) -> Vec<sock_filter> {
    let mut filter = Filter(Vec::with_capacity(200));
    // The numbers of the calls mean others in programs for 32 bits.
    filter.load(offset_of!(libc::seccomp_data, arch));
    filter.unless_equal_skip(ARCHITECTURE, 1);
    filter.add(libc::BPF_JMP | libc::BPF_JA, 1, 0, 0);
    filter.answer(libc::SECCOMP_RET_KILL_PROCESS);
    // What is not named here is refused below. That includes the second set of numbers that some
    // kernels have on x86-64, with a bit of its own.
    filter.load(offset_of!(libc::seccomp_data, nr));
    if matches!(kind, Kind::Decoders | Kind::DecodersOnCard | Kind::Network) {
        for number in [libc::SYS_mprotect, libc::SYS_mmap] {
            filter.call(number, |filter| {
                filter.load_argument(2);
                filter.mask(libc::PROT_EXEC as u32);
                filter.only(&[0], libc::EACCES);
            });
        }
    }
    if matches!(kind, Kind::Graphics | Kind::Drawing) {
        for number in ALLOWED_FOR_DRIVERS {
            filter.unless_equal_skip(*number as u32, 1);
            filter.answer(libc::SECCOMP_RET_ALLOW);
        }
        // Not to make or to empty files, wherever they are.
        filter.call(libc::SYS_openat, |filter| {
            filter.load_argument(2);
            filter.mask((libc::O_CREAT | libc::O_TRUNC) as u32);
            filter.only(&[0], libc::EACCES);
        });
        // All calls to devices, apart from those that type into a console.
        filter.call(libc::SYS_ioctl, |filter| {
            filter.load_argument(1);
            for typing in [libc::TIOCSTI as u32, TIOCLINUX] {
                filter.unless_equal_skip(typing, 1);
                filter.refuse(libc::ENOTTY);
            }
            filter.answer(libc::SECCOMP_RET_ALLOW);
        });
        // Mesa asks whether two open files are the same device.
        filter.call(libc::SYS_kcmp, |filter| {
            filter.load_argument(0);
            filter.only(&[std::process::id()], libc::EPERM);
        });
    }
    if kind == Kind::DecodersOnCard {
        // Nothing else that it has open knows calls with this letter.
        filter.call(libc::SYS_ioctl, |filter| {
            filter.load_argument(1);
            filter.mask(0xff00);
            filter.unless_equal_skip(CARD, 2 * CARD_COMMON.len() as u8 + 6);
            filter.load_argument(1);
            filter.mask(0xff);
            for number in CARD_COMMON {
                filter.unless_equal_skip(*number, 1);
                filter.answer(libc::SECCOMP_RET_ALLOW);
            }
            let at_least = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
            filter.add(at_least, CARD_DRIVER.end, 2, 0);
            filter.add(at_least, CARD_DRIVER.start, 0, 1);
            filter.answer(libc::SECCOMP_RET_ALLOW);
            filter.refuse(libc::ENOTTY);
        });
    }
    for number in ALLOWED {
        filter.unless_equal_skip(*number as u32, 1);
        filter.answer(libc::SECCOMP_RET_ALLOW);
    }

    filter.call(libc::SYS_fcntl, |filter| {
        filter.load_argument(1);
        let commands = [
            libc::F_GETFL,
            libc::F_SETFL,
            libc::F_GETFD,
            libc::F_SETFD,
            libc::F_DUPFD_CLOEXEC,
            libc::F_ADD_SEALS,
            libc::F_GET_SEALS,
        ];
        filter.only(&commands.map(|command| command as u32), libc::EPERM);
    });
    // Two ends that are connected to each other from the start. A datagram socket could still
    // write to others.
    filter.call(libc::SYS_socketpair, |filter| {
        filter.load_argument(0);
        // The library that waits for connections has a pair of the other kind, connected as well.
        let has_streams = kind == Kind::Network;
        filter.unless_equal_skip(libc::AF_UNIX as u32, if has_streams { 6 } else { 4 });
        filter.load_argument(1);
        filter.mask(!(libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u32);
        if has_streams {
            filter.unless_equal_skip(libc::SOCK_STREAM as u32, 1);
            filter.answer(libc::SECCOMP_RET_ALLOW);
        }
        filter.unless_equal_skip(libc::SOCK_SEQPACKET as u32, 1);
        filter.answer(libc::SECCOMP_RET_ALLOW);
        filter.refuse(libc::EPERM);
    });
    // Threads, but not processes. The C library does without the newer call, whose arguments a
    // filter cannot see.
    filter.call(libc::SYS_clone3, |filter| filter.refuse(libc::ENOSYS));
    filter.call(libc::SYS_clone, |filter| {
        let thread = libc::CLONE_VM
            | libc::CLONE_FS
            | libc::CLONE_FILES
            | libc::CLONE_SIGHAND
            | libc::CLONE_THREAD
            | libc::CLONE_SYSVSEM;
        let harmless = libc::CLONE_SETTLS
            | libc::CLONE_PARENT_SETTID
            | libc::CLONE_CHILD_CLEARTID
            | libc::CLONE_CHILD_SETTID
            | libc::CLONE_DETACHED;
        filter.load_argument(0);
        filter.mask(!harmless as u32);
        filter.only(&[thread as u32], libc::EPERM);
    });
    // Signals for itself, for ending with `abort`. The JavaScript engine reads its own memory with
    // the other one, where it does not know whether there is any.
    for number in [libc::SYS_tgkill, libc::SYS_process_vm_readv] {
        filter.call(number, |filter| {
            filter.load_argument(0);
            filter.only(&[std::process::id()], libc::EPERM);
        });
    }
    filter.call(libc::SYS_prctl, |filter| {
        filter.load_argument(0);
        let options = [libc::PR_SET_NAME, libc::PR_GET_NAME, libc::PR_SET_VMA];
        filter.only(&options.map(|option| option as u32), libc::EINVAL);
    });
    // Reads the limits of this process. Setting one needs the third argument.
    filter.call(libc::SYS_prlimit64, |filter| {
        filter.load_argument(0);
        filter.unless_equal_skip(0, 5);
        filter.load_argument(2);
        filter.unless_equal_skip(0, 3);
        filter.load(offset_of!(libc::seccomp_data, args) + 8 * 2 + 4);
        filter.only(&[0], libc::EPERM);
    });
    // On which processors this thread may run.
    filter.call(libc::SYS_sched_setaffinity, |filter| {
        filter.load_argument(0);
        filter.only(&[0], libc::EPERM);
    });
    // The error output is not a console. Others have calls that type into one.
    filter.call(libc::SYS_ioctl, |filter| filter.refuse(libc::ENOTTY));
    // `File::metadata` tries this first, and can do without it.
    filter.call(libc::SYS_statx, |filter| filter.refuse(libc::ENOSYS));
    filter.refuse(libc::EACCES);
    filter.0
}

fn filter_calls(kind: Kind) -> io::Result<()> {
    let mut filter = filter(kind);
    let program = sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the program lives until the call returns.
    let result = check(unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &raw const program,
        )
    })?;
    match result {
        0 => Ok(()),
        // The number of a thread that has another filter.
        _ => Err(io::Error::other("a thread could not be locked in")),
    }
}
