//! What compiling and kept machine code cost and saved in this process, for measurements. Nothing of this leaves the process unless the
//! embedder asks for it with [`report`].

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::string::String;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use j8executor::counts;

macro_rules! counters {
    ($($(#[$doc:meta])* $name:ident)*) => {
        $($(#[$doc])* pub(crate) static $name: AtomicU64 = AtomicU64::new(0);)*
        fn all() -> impl Iterator<Item = (&'static str, u64)> {
            [$((stringify!($name), $name.load(Relaxed))),*].into_iter()
        }
    };
}

counters! {
    /// Functions of scripts that were compiled, each version counted, those of them that are to be kept, and what failed.
    COMPILED COMPILED_TO_KEEP COMPILE_FAILED
    /// The processor time of the threads that compile, for scripts and for WebAssembly, and what of it was for code to keep.
    COMPILE_CPU_NS COMPILE_KEEP_CPU_NS WASM_CPU_NS
    COMPILE_WALL_NS COMPILED_BYTES
    /// The most jobs that waited at once, and how long all of them waited.
    QUEUE_MOST QUEUE_WAIT_NS
    /// Since the process began, until the first function had machine code of either kind.
    FIRST_MADE_NS FIRST_FOUND_NS
    /// Scripts that pages loaded, those that may last, those known from before, those whose code came from another process, and those that
    /// got the code of a version before them.
    SCRIPTS SCRIPTS_LASTING SCRIPTS_KNOWN SCRIPTS_GIVEN SCRIPTS_CHANGED
    /// Looking for functions: how often, with what success, and how long it took, for which digests are made.
    LOOKUPS HITS FIND_NS
    /// What compiling the functions that were found had taken, says the process that did it.
    AVOIDED_CPU_NS
    /// What another process gave: how long the first script waited for it, its size, and how long reading and copying took.
    GIVEN_BYTES GIVEN_WAIT_NS GIVEN_REFUSED
    PARSE_NS PARSED_FUNCTIONS PARSED_BYTES PARSE_FAILED
    /// Giving code away.
    GIVE_NS GIVES GAVE_BYTES GAVE_LASTING_BYTES
    /// Functions left out as not worth it.
    NOT_WORTH
}

pub(crate) fn add(to: &AtomicU64, n: u64) {
    to.fetch_add(n, Relaxed);
}

pub(crate) fn most(of: &AtomicU64, n: u64) {
    of.fetch_max(n, Relaxed);
}

pub(crate) fn time(to: &AtomicU64, since: Instant) {
    add(to, nanos(since.elapsed()));
}

pub(crate) fn nanos(time: Duration) -> u64 {
    u64::try_from(time.as_nanos()).unwrap_or(u64::MAX)
}

fn start() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Notes when this first happened.
pub(crate) fn first(of: &AtomicU64) {
    if of.load(Relaxed) == 0 {
        let _ = of.compare_exchange(0, nanos(start().elapsed()).max(1), Relaxed, Relaxed);
    }
}

/// Begins the time that [`FIRST_MADE_NS`] is from.
pub(crate) fn begin() {
    start();
}

/// The processor time that this thread took, or the time of day where that is not known.
#[cfg(unix)]
pub(crate) fn thread_time() -> Duration {
    // SAFETY: it is written before it is read, and zeros are valid too.
    unsafe {
        let mut time: libc::timespec = core::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time);
        Duration::new(time.tv_sec.unsigned_abs(), time.tv_nsec.unsigned_abs() as u32)
    }
}

#[cfg(not(unix))]
pub(crate) fn thread_time() -> Duration {
    start().elapsed()
}

/// All counters as one line of JSON. Call it on the thread that runs scripts, whose processor time is in it.
pub fn report() -> String {
    let own = [
        ("PAGE_THREAD_CPU_NS", nanos(thread_time())),
        ("AGE_NS", nanos(start().elapsed())),
        ("FUNCTIONS_RAN", counts::RAN.load(Relaxed)),
        ("FUNCTIONS_FOUND", counts::FOUND.load(Relaxed)),
        ("FUNCTIONS_FOUND_USED", counts::FOUND_USED.load(Relaxed)),
        ("FUNCTIONS_MADE_USED", counts::MADE_USED.load(Relaxed)),
        ("SEEN_INTERPRETED", counts::SEEN[0].load(Relaxed)),
        ("SEEN_MADE", counts::SEEN[1].load(Relaxed)),
        ("SEEN_FOUND", counts::SEEN[2].load(Relaxed)),
    ];
    let parts: std::vec::Vec<_> = all().chain(own).map(|(name, n)| std::format!("\"{}\":{n}", name.to_ascii_lowercase())).collect();
    std::format!("{{{}}}", parts.join(","))
}
