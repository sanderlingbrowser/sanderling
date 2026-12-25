use std::num::NonZeroUsize;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use functable::Executor;
use j8framework::{Error, Platform, Scope, Task};
use moremath::ThreadMulti;

#[cfg(all(feature = "held", any(target_os = "linux", target_os = "macos", windows), any(target_arch = "x86_64", target_arch = "aarch64")))]
mod held;
#[cfg(all(feature = "held", any(target_os = "linux", target_os = "macos", windows), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub use held::Held;

const LOCALE_VARS: [&str; 3] = ["LC_ALL", "LC_MESSAGES", "LANG"];

const ZONEINFO: &str = "zoneinfo/";

const LOCALTIME: &str = "/etc/localtime";

/// Threads for work on much data at once. They start with the first such work: most runtimes never have any.
struct Threads {
    count: OnceLock<usize>,
    pool: OnceLock<ThreadMulti>,
}

impl Threads {
    /// The most threads that all runtimes share.
    const MOST: usize = 8;

    const fn new() -> Self {
        Self { count: OnceLock::new(), pool: OnceLock::new() }
    }

    fn count(&self) -> usize {
        *self.count.get_or_init(|| std::thread::available_parallelism().map_or(1, NonZeroUsize::get).min(Self::MOST))
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        self.pool.get_or_init(|| ThreadMulti::from(NonZeroUsize::new(self.count()).unwrap_or(NonZeroUsize::MIN))).execute(tasks);
    }
}

/// One pool for all runtimes of the process. A browser has a runtime for each site and frame, and a pool for each of them
/// would mean hundreds of idle threads. Calls from several threads at once are fine, `ThreadMulti` has no lock.
static SHARED: Threads = Threads::new();

enum Pool {
    Shared,
    Own(Threads),
}

impl Pool {
    fn threads(&self) -> &Threads {
        match self {
            Self::Shared => &SHARED,
            Self::Own(threads) => threads,
        }
    }
}

pub struct DefaultPlatform {
    pool: Pool,
    start: Instant,
    host: Host,
}

struct Host {
    locale: Option<String>,
    time_zone: Option<String>,
}

impl Host {
    fn detect() -> Self {
        Self { locale: Self::locale(), time_zone: Self::time_zone() }
    }

    fn locale() -> Option<String> {
        let Some(posix) = LOCALE_VARS.iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty())) else { return Self::chosen_locale() };
        let tag = posix.split(['.', '@']).next().unwrap_or_default().replace('_', "-");
        (!tag.is_empty() && tag != "C" && tag != "POSIX").then_some(tag)
    }

    /// The language that the user chose in the system's settings, where programs are not told through the environment.
    #[cfg(any(windows, target_os = "macos"))]
    fn chosen_locale() -> Option<String> {
        sys_locale::get_locale()
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn chosen_locale() -> Option<String> {
        None
    }

    fn time_zone() -> Option<String> {
        let named = |path: &str| path.rsplit_once(ZONEINFO).map_or_else(|| path.to_owned(), |(_, name)| name.to_owned());
        match std::env::var("TZ") {
            Ok(tz) if !tz.is_empty() => Some(named(tz.trim_start_matches(':'))),
            #[cfg(windows)]
            _ => jiff::tz::TimeZone::try_system().ok()?.iana_name().map(str::to_owned),
            #[cfg(not(windows))]
            _ => std::fs::read_link(LOCALTIME).ok().and_then(|p| p.to_str().and_then(|p| p.rsplit_once(ZONEINFO)).map(|(_, name)| name.to_owned())),
        }
    }
}

impl Default for DefaultPlatform {
    fn default() -> Self {
        Self { pool: Pool::Shared, start: Instant::now(), host: Host::detect() }
    }
}

impl From<NonZeroUsize> for DefaultPlatform {
    fn from(n: NonZeroUsize) -> Self {
        Self { pool: Pool::Own(Threads { count: OnceLock::from(n.get()), pool: OnceLock::new() }), start: Instant::now(), host: Host::detect() }
    }
}

impl j8framework::Pool for DefaultPlatform {
    fn threads(&self) -> usize {
        self.pool.threads().count()
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        self.pool.threads().run(tasks);
    }
}

impl Platform for DefaultPlatform {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn wall_clock(&self) -> Duration {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
    }

    fn load_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), Error> {
        let base = std::path::Path::new(referrer).parent().unwrap_or_else(|| std::path::Path::new("."));
        let read = dunce::canonicalize(base.join(specifier)).and_then(|path| Ok((path.display().to_string(), std::fs::read_to_string(&path)?)));
        read.map_err(|_| scope.module_not_found(referrer, specifier))
    }

    fn locale(&self) -> Option<String> {
        self.host.locale.clone()
    }

    fn time_zone(&self) -> Option<String> {
        self.host.time_zone.clone()
    }

    fn print(&self, line: &str) {
        println!("{line}");
    }
}
