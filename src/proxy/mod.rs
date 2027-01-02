//! Which proxy a request goes through: what an extension has chosen, or else what the system's
//! settings say. Changes count at once, for the next request.
//!
//! The network's threads ask [`Proxies`] for each request. Fixed proxies are looked up there. If a
//! script chooses (`FindProxyForURL`), it runs in a page of its own that nobody sees, away from
//! everything else, see `script.rs`.

mod chosen;
mod script;
mod system;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use net::own_client::Problem;
use net::proxy::{self, Choice, Chooser, Routes, Rules, Server};
use serde_json::Value;
use servo::{Downloader, EventLoopWaker};
use tokio::sync::Notify;
use tokio::time::timeout_at;
use url::Url;

pub use self::script::Runner;
use self::script::{Script, Source};

/// How long requests wait for the system's settings. Longer than this, a slow desktop service
/// would keep pages from opening.
const LONGEST_WAIT: Duration = Duration::from_secs(1);
/// When to look for a script in the network again, which can be another one by now.
const DETECT_AFTER: Duration = Duration::from_secs(5 * 60);

/// Which proxies to use. The first part that leads to something counts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// Whether to ask the network for the address of a script.
    pub detects: bool,
    pub script: Option<Source>,
    /// Whether nothing may be opened while the script cannot be used.
    pub is_mandatory: bool,
    /// None of them means no proxy.
    pub rules: Rules,
}

/// Shared with the network's threads.
#[derive(Clone)]
pub struct Proxies(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    /// For requests that came before the system's settings.
    known: Notify,
    waker: OnceLock<Waker>,
    /// None before the engine runs.
    downloader: Mutex<Option<Downloader>>,
    failed: Mutex<Vec<Server>>,
    /// Called with the host that a script comes from.
    allow: Box<dyn Fn(&str) + Send + Sync>,
}

type Waker = Mutex<Box<dyn EventLoopWaker>>;

struct State {
    system: System,
    /// From variables such as `http_proxy`, for when the system has none.
    variables: Rules,
    /// What an extension wants. None leaves it to the system.
    chosen: Option<Settings>,
    /// Where the choice of the last extension is kept for private windows, and what was read.
    file: Option<(PathBuf, Option<SystemTime>)>,
    detection: Detection,
    active: Active,
}

enum System {
    /// It is not used.
    Off,
    /// Being read since then.
    Unknown(Instant),
    Known(Settings),
}

#[derive(Default)]
struct Detection {
    is_running: bool,
    at: Option<Instant>,
    found: Option<Url>,
}

#[derive(Clone)]
enum Active {
    /// The system's settings are not there yet, but will be soon.
    Unknown(Instant),
    Rules(Arc<Rules>),
    Script(Arc<Script>),
}

impl Proxies {
    /// `variables` are such as `http_proxy`. With `follows_system`, the system's settings are read,
    /// on other threads where that takes a while. `allow` is told the hosts that scripts come from,
    /// which are often in the local network.
    pub fn new(
        variables: Rules,
        follows_system: bool,
        allow: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        // On Linux many desktops have no such settings, so whoever sets the variables means them.
        let follows_system =
            follows_system && !(cfg!(target_os = "linux") && !variables.is_empty());
        let system = match follows_system {
            true => System::Unknown(Instant::now()),
            false => System::Off,
        };
        let proxies = Self(Arc::new(Shared {
            state: Mutex::new(State {
                system,
                variables,
                chosen: None,
                file: None,
                detection: Detection::default(),
                active: Active::Rules(Arc::default()),
            }),
            known: Notify::new(),
            waker: OnceLock::new(),
            downloader: Mutex::default(),
            failed: Mutex::default(),
            allow: Box::new(allow),
        }));
        proxies.update(|_| {});
        if follows_system {
            system::follow(&proxies);
        }
        proxies
    }

    /// Has the network's threads ask this from now on.
    pub fn use_for_all(&self) {
        proxy::set_chooser(Some(Arc::new(self.clone())));
    }

    /// Called when [`Runner::tick`] has something to do, or [`Proxies::take_failed`].
    pub fn set_waker(&self, waker: Box<dyn EventLoopWaker>) {
        let _ = self.0.waker.set(Mutex::new(waker));
    }

    /// For getting scripts.
    pub fn set_downloader(&self, downloader: Downloader) {
        let state = self.state();
        if let Active::Script(script) = &state.active {
            script.load(Some(&downloader));
        }
        *lock(&self.0.downloader) = Some(downloader);
    }

    /// What an extension wants. None leaves it to the system.
    pub fn set_chosen(&self, settings: Option<Settings>) {
        self.update(|state| state.chosen = settings);
    }

    /// For private windows, where no extensions run: does as the file says that [`keep`] writes.
    pub fn choose_from(&self, file: PathBuf) {
        self.state().file = Some((file, None));
        self.read_file();
    }

    fn read_file(&self) {
        let mut state = self.state();
        let Some((path, seen)) = &mut state.file else {
            return;
        };
        let changed = path.metadata().and_then(|file| file.modified()).ok();
        if *seen == changed {
            return;
        }
        *seen = changed;
        let value = std::fs::read(path).ok();
        drop(state);
        let value = value.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let settings = value.and_then(|value| Settings::from_extension(&value["active"]).ok());
        self.set_chosen(settings.flatten());
    }

    /// Looks again. The system's settings are another window, so the browser gets the focus after
    /// they were changed.
    pub fn refresh(&self) {
        self.read_file();
        if !matches!(self.state().system, System::Off) {
            system::read_again(self);
        }
        self.update(|state| {
            let is_old = |at: Instant| at.elapsed() > DETECT_AFTER;
            if state.detection.at.is_some_and(is_old) {
                state.detection.at = None;
            }
        });
    }

    fn set_system(&self, settings: Settings) {
        self.update(|state| {
            if matches!(&state.system, System::Known(old) if *old != settings) {
                // Such as after a change to another network.
                state.detection.at = None;
            }
            state.system = System::Known(settings);
        });
        self.0.known.notify_waiters();
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        change(&mut state);
        let wanted = match (&state.chosen, &state.system) {
            (Some(chosen), _) => chosen.clone(),
            (None, System::Unknown(since)) => {
                state.active = Active::Unknown(*since);
                return;
            }
            (None, System::Known(settings)) => settings.clone(),
            (None, System::Off) => Settings::default(),
        };
        if wanted.detects && !state.detection.is_running && state.detection.at.is_none() {
            state.detection.is_running = true;
            self.detect();
        }
        let detected = state.detection.found.clone().filter(|_| wanted.detects);
        let source = detected.map(Source::Address).or(wanted.script);
        let mut rules = wanted.rules;
        if state.chosen.is_none() && source.is_none() && rules.is_empty() {
            rules = state.variables.clone();
        }
        let is_same = match (&state.active, &source) {
            (Active::Rules(old), None) => **old == rules,
            (Active::Script(old), Some(source)) => old.is(source, wanted.is_mandatory, &rules),
            _ => false,
        };
        if is_same {
            return;
        }
        state.active = match source {
            None => Active::Rules(Arc::new(rules)),
            Some(source) => {
                if let Source::Address(url) = &source {
                    (self.0.allow)(url.host_str().unwrap_or_default());
                }
                let script = Script::new(source, wanted.is_mandatory, rules, self.clone());
                script.load(lock(&self.0.downloader).as_ref());
                Active::Script(script)
            }
        };
        drop(state);
        proxy::forget_failures();
        // The page of the script before is not needed any more.
        self.wake();
    }

    /// Asks the network for a script. Pages do not wait for that, because nearly no network has one
    /// and it can take seconds to find out.
    fn detect(&self) {
        let proxies = self.clone();
        let thread = std::thread::Builder::new().name("Proxy detection".into());
        // Without the thread there is none.
        let _ = thread.spawn(move || {
            let found = system::detect();
            proxies.update(|state| {
                state.detection = Detection {
                    is_running: false,
                    at: Some(Instant::now()),
                    found,
                };
            });
        });
    }

    /// The proxies that have failed since this was last called.
    pub fn take_failed(&self) -> Vec<Server> {
        std::mem::take(&mut *lock(&self.0.failed))
    }

    fn script(&self) -> Option<Arc<Script>> {
        match &self.state().active {
            Active::Script(script) => Some(script.clone()),
            _ => None,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0.state)
    }

    fn wake(&self) {
        if let Some(waker) = self.0.waker.get() {
            lock(waker).wake();
        }
    }
}

impl Chooser for Proxies {
    fn choose(&self, url: &Url) -> Choice {
        let active = self.state().active.clone();
        match active {
            Active::Rules(rules) => Choice::Now(rules.routes(url)),
            Active::Script(script) => script.choose(url),
            Active::Unknown(since) => {
                let (proxies, url) = (self.clone(), url.clone());
                Choice::Later(Box::pin(async move {
                    proxies.wait_until_known(since + LONGEST_WAIT).await;
                    match proxies.choose(&url) {
                        Choice::Now(routes) => Ok(routes),
                        Choice::Later(answer) => answer.await,
                    }
                }))
            }
        }
    }

    fn failed(&self, server: &Server) {
        let mut failed = lock(&self.0.failed);
        if !failed.contains(server) {
            failed.push(server.clone());
            drop(failed);
            self.wake();
        }
    }
}

impl Proxies {
    /// The way for a request with a secret of the user: only what the system says. If an extension
    /// has chosen a proxy, there is none, as going around that could give away where the user is.
    pub async fn own_routes(self, url: Url) -> Result<Routes, Problem> {
        loop {
            let active = {
                let state = self.state();
                if state.chosen.is_some() {
                    return Err(Problem::Unsafe);
                }
                state.active.clone()
            };
            let choice = match active {
                Active::Rules(rules) => Choice::Now(rules.routes(&url)),
                Active::Script(script) => script.choose(&url),
                Active::Unknown(since) => {
                    self.wait_until_known(since + LONGEST_WAIT).await;
                    continue;
                }
            };
            return match choice {
                Choice::Now(routes) => Ok(routes),
                Choice::Later(answer) => answer.await.map_err(|_| Problem::Unreachable),
            };
        }
    }

    async fn wait_until_known(&self, limit: Instant) {
        let known = self.0.known.notified();
        if !matches!(self.state().active, Active::Unknown(_)) {
            return;
        }
        if timeout_at(limit.into(), known).await.is_err() {
            // Whatever the answer is, it counts once it comes.
            self.update(|state| {
                if matches!(state.system, System::Unknown(_)) {
                    state.system = System::Known(Settings::default());
                }
            });
        }
    }
}

/// Writes which proxies an extension wants, for [`Proxies::choose_from`].
pub fn keep(file: &Path, all: &Value) -> io::Result<()> {
    crate::whole_file::write(file, all.to_string().as_bytes())
}

/// `DIRECT`, for what never goes through a proxy.
fn direct() -> Routes {
    proxy::direct()
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_go_where_an_extension_says() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let system = Rules::from_variables("", "http://10.0.0.1:3128", "", "");
        let proxies = Proxies::new(system, false, |_| {});
        let routes = || {
            let url = Url::parse("https://a.example/").unwrap();
            runtime.block_on(proxies.clone().own_routes(url))
        };
        let found = routes();
        let Ok([proxy::Route::Through(server)]) = found.as_deref().map(|routes| &routes[..]) else {
            panic!("the system's proxy is taken");
        };
        assert_eq!(server.to_string(), "http://10.0.0.1:3128");
        proxies.set_chosen(Some(Settings::default()));
        assert_eq!(routes().unwrap_err(), Problem::Unsafe);
        proxies.set_chosen(None);
        assert!(routes().is_ok());
    }
}
