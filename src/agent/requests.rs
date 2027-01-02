//! What the pages of an agent may ask the network for, and whether they are still waiting for it.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use net::request_filter::{Action, Moment, RequestFilter, Stage, Verdict, Wait};
use net_traits::request::{Destination, Origin, Request, RequestId};
use sanderling::ad_block::{AdBlocker, Answer};
use sanderling::local_network::{is_local, is_localhost, name_of};
use servo::WebViewId;
use url::{Host, Url};

/// The stages that `Requests` has to hear of.
pub const STAGES: [Stage; 5] = [
    Stage::BeforeRequest,
    Stage::BeforeRedirect,
    Stage::ResponseStarted,
    Stage::Completed,
    Stage::ErrorOccurred,
];

/// How long a request can hold up an answer to the agent. Some never end.
const PAGE_LIMIT: Duration = Duration::from_secs(30);
const FILE_LIMIT: Duration = Duration::from_secs(4);
const DATA_LIMIT: Duration = Duration::from_millis(2500);

/// What is different for a program that tests web sites.
#[derive(Clone, Copy, Default)]
pub struct Rules {
    /// Pages from files can be opened.
    pub allows_files: bool,
    /// Sites on the internet may send a tab to a local page that the program has opened before.
    pub may_lead_back: bool,
}

pub struct Requests {
    rules: Rules,
    blocker: Arc<AdBlocker>,
    running: Mutex<HashMap<RequestId, Running>>,
    /// How asking for the page of a tab went last.
    pages: Mutex<HashMap<WebViewId, Outcome>>,
    /// Requests for pages that nobody has opened yet. How they end says nothing about a tab.
    early: Mutex<HashSet<RequestId>>,
    /// Goes up when a request starts or ends.
    changes: AtomicU64,
    /// What is known about the names of hosts.
    names: Mutex<HashMap<String, Standing>>,
}

/// Where the name of a host leads. One that has ever led to the internet can never lead into the
/// local network after that, which is how sites get at what is there ("DNS rebinding").
#[derive(Clone, Copy, Debug, PartialEq)]
enum Standing {
    /// The agent has opened it, or a page in the local network uses it, so either is fine.
    Open,
    Local,
    Public,
}

struct Running {
    webview: WebViewId,
    /// Whether this is for another page, and not a part of the one that is there.
    is_page: bool,
    since: Instant,
    limit: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Status(u16),
    Failed(String),
}

impl Requests {
    pub fn new(blocker: Arc<AdBlocker>, rules: Rules) -> Self {
        Self {
            rules,
            blocker,
            running: Mutex::default(),
            early: Mutex::default(),
            pages: Mutex::default(),
            changes: AtomicU64::default(),
            names: Mutex::default(),
        }
    }

    /// Whether a page still waits for something that may change what is on it.
    pub fn is_waiting(&self, webview: WebViewId) -> bool {
        lock(&self.running)
            .values()
            .any(|running| running.webview == webview && running.since.elapsed() < running.limit)
    }

    /// Whether a tab still waits for the page itself.
    pub fn is_waiting_for_page(&self, webview: WebViewId) -> bool {
        lock(&self.running)
            .values()
            .any(|running| running.webview == webview && running.is_page && running.since.elapsed() < running.limit)
    }

    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    pub fn take_outcome(&self, webview: WebViewId) -> Option<Outcome> {
        lock(&self.pages).remove(&webview)
    }

    /// Notes that the agent itself opens this address, which may then be in the local network.
    pub fn choose(&self, url: &Url) {
        if let Some(host) = url.host_str() {
            self.choose_host(host);
        }
    }

    pub fn choose_host(&self, host: &str) {
        let mut names = lock(&self.names);
        names.entry(name_of(host)).or_insert(Standing::Open);
    }

    /// Whether this is on this computer or in the local network, as far as is known.
    fn is_local(&self, url: &Url) -> bool {
        match url.host() {
            Some(Host::Ipv4(address)) => is_local(address.into()),
            Some(Host::Ipv6(address)) => is_local(address.into()),
            Some(Host::Domain(name)) => {
                is_localhost(name) || lock(&self.names).get(&name_of(name)) == Some(&Standing::Local)
            }
            None => false,
        }
    }

    pub fn is_forbidden(&self, url: &Url) -> bool {
        is_forbidden(url) && !(self.rules.allows_files && url.scheme() == "file")
    }

    /// Whether a page may ask for this address. Sites on the internet must not reach into the local
    /// network, and must not send the agent there either.
    fn may_ask(&self, request: &Request) -> bool {
        let url = request.current_url();
        let url = url.as_url();
        if self.is_forbidden(url) {
            return false;
        }
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return true;
        }
        let before = request.url_list.iter().rev().nth(1);
        let is_from_local = match (before, &request.origin) {
            // A redirect.
            (Some(before), _) => self.is_local(before.as_url()),
            (None, Origin::Origin(origin)) => {
                let origin = Url::parse(&origin.ascii_serialization());
                origin.is_ok_and(|origin| self.is_local(&origin))
            }
            (None, Origin::Client) => false,
        };
        // What the agent opens has no page that it comes from.
        let is_from_page = matches!(&request.origin, Origin::Origin(origin) if origin.is_tuple());
        let is_chosen =
            before.is_none() && !is_from_page && request.destination == Destination::Document;
        let Some(host) = url.host_str() else {
            return false;
        };
        let mut names = lock(&self.names);
        if is_from_local {
            names.entry(name_of(host)).or_insert(Standing::Open);
            return true;
        }
        let standing = names.get(&name_of(host)).copied();
        drop(names);
        // The names of the pages that the agent opens are noted by `choose`.
        // Signing in on another site often ends on the page that is being tested.
        let leads_back = self.rules.may_lead_back && request.destination == Destination::Document;
        !self.is_local(url)
            || is_chosen && standing.is_some()
            || leads_back && standing == Some(Standing::Open)
    }

    pub fn page_closed(&self, webview: WebViewId) {
        self.blocker.page_closed(webview);
        lock(&self.pages).remove(&webview);
        lock(&self.running).retain(|_, running| running.webview != webview);
    }
}

/// How long a request counts. None for what the agent can do without, such as pictures.
fn limit(destination: Destination) -> Option<Duration> {
    match destination {
        Destination::Document => Some(PAGE_LIMIT),
        Destination::Frame | Destination::IFrame | Destination::Script | Destination::Style => {
            Some(FILE_LIMIT)
        }
        // `fetch` and `XMLHttpRequest`.
        Destination::None => Some(DATA_LIMIT),
        _ => None,
    }
}

impl RequestFilter for Requests {
    fn check(&self, request: &Request) -> Verdict {
        let action = if !self.may_ask(request) {
            Action::Block
        } else {
            match self.blocker.check(request) {
                Answer::Pass => Action::Continue,
                Answer::Block => Action::Block,
                Answer::Empty => Action::Empty,
            }
        };
        Verdict {
            action,
            ..Verdict::default()
        }
    }

    // An agent's click has no pause between down and up, so there is nothing to win.
    fn check_early_page(&self, request: &Request) -> Verdict {
        lock(&self.early).insert(request.id);
        Verdict {
            action: Action::Block,
            ..Verdict::default()
        }
    }

    fn check_addresses(&self, host: &str, addresses: &mut Vec<SocketAddr>) {
        addresses.retain(|address| !is_link_local(address.ip()));
        if is_localhost(host) {
            return;
        }
        let mut names = lock(&self.names);
        let standing = names.get(&name_of(host)).copied();
        let has_public = addresses.iter().any(|address| !is_local(address.ip()));
        if has_public || !matches!(standing, Some(Standing::Open | Standing::Local)) {
            addresses.retain(|address| !is_local(address.ip()));
        }
        if !addresses.is_empty() {
            let standing = if has_public { Standing::Public } else { Standing::Local };
            names.insert(name_of(host), standing);
        }
    }

    fn is_local(&self, host: &str) -> Option<bool> {
        if let Ok(address) = host.trim_matches(['[', ']']).parse() {
            return Some(is_local(address));
        }
        if is_localhost(host) {
            return Some(true);
        }
        match lock(&self.names).get(&name_of(host))? {
            Standing::Local => Some(true),
            Standing::Public => Some(false),
            Standing::Open => None,
        }
    }

    fn watch(&self, moment: Moment) -> Option<Wait> {
        let request = moment.request;
        let webview = request.target_webview_id?;
        let ends = matches!(moment.stage, Stage::Completed | Stage::ErrorOccurred);
        let is_early = if ends {
            lock(&self.early).remove(&request.id)
        } else {
            lock(&self.early).contains(&request.id)
        };
        if request.destination == Destination::Document && !is_early {
            let outcome = match moment.stage {
                Stage::ResponseStarted => (moment.status)
                    .and_then(|status| status.try_code())
                    .map(|code| Outcome::Status(code.as_u16())),
                Stage::ErrorOccurred if !self.may_ask(request) => Some(Outcome::Failed(
                    "pages on the internet may not lead to this computer or its local network"
                        .into(),
                )),
                Stage::ErrorOccurred => {
                    let error = moment.error.map(|error| format!("{error:?}"));
                    Some(Outcome::Failed(error.unwrap_or_default()))
                }
                _ => None,
            };
            if let Some(outcome) = outcome {
                lock(&self.pages).insert(webview, outcome);
            }
        }
        match moment.stage {
            Stage::BeforeRequest => {
                let limit = limit(request.destination)
                    .filter(|_| matches!(request.current_url().scheme(), "http" | "https"))?;
                let running = Running {
                    webview,
                    is_page: request.destination == Destination::Document,
                    since: Instant::now(),
                    limit,
                };
                lock(&self.running).insert(request.id, running);
            }
            Stage::Completed | Stage::ErrorOccurred => {
                lock(&self.running).remove(&request.id)?;
            }
            _ => return None,
        }
        self.changes.fetch_add(1, Ordering::AcqRel);
        None
    }
}

/// Whether no page of an agent may load this, not even as a part of it. A page can tell an agent
/// lies to make it fetch such things, and to then hand them over.
pub fn is_forbidden(url: &Url) -> bool {
    match url.scheme() {
        "http" | "https" | "ws" | "wss" => match url.host() {
            // Where cloud machines get their passwords from. Link-local addresses have no other
            // use for web pages. Other addresses in the local network are fine, as people have
            // agents test their own sites.
            Some(Host::Ipv4(address)) => is_link_local(address.into()),
            Some(Host::Ipv6(address)) => is_link_local(address.into()),
            Some(Host::Domain(name)) => {
                let name = name.trim_end_matches('.');
                name == "metadata" || name == "metadata.google.internal"
            }
            None => false,
        },
        "about" | "data" | "blob" | "javascript" => false,
        // Files, and the inside of the browser.
        _ => true,
    }
}

fn is_link_local(address: IpAddr) -> bool {
    const AWS: Ipv6Addr = Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);
    match address.to_canonical() {
        // The last one is Alibaba Cloud's.
        IpAddr::V4(address) => address.is_link_local() || address.octets() == [100, 100, 100, 200],
        IpAddr::V6(address) => address.is_unicast_link_local() || address == AWS,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_move_into_the_local_network() {
        let requests = Requests::new(Arc::default(), Rules::default());
        let look_up = |host: &str, addresses: &[&str]| {
            let mut addresses: Vec<SocketAddr> = addresses
                .iter()
                .map(|address| SocketAddr::new(address.parse().unwrap(), 80))
                .collect();
            requests.check_addresses(host, &mut addresses);
            let left: Vec<_> = addresses.iter().map(|address| address.ip().to_string()).collect();
            left.join(" ")
        };
        requests.choose(&Url::parse("http://my.test/").unwrap());
        requests.choose(&Url::parse("http://evil.test/").unwrap());
        // The agent opened this one.
        assert_eq!(look_up("my.test", &["127.0.0.1"]), "127.0.0.1");
        // A page did this.
        assert_eq!(look_up("other.test", &["127.0.0.1", "10.0.0.1"]), "");
        assert_eq!(look_up("evil.test", &["10.0.0.1", "1.1.1.1"]), "1.1.1.1");
        assert_eq!(look_up("evil.test", &["127.0.0.1"]), "");
        assert_eq!(look_up("my.test", &["169.254.169.254", "fd00:ec2::254"]), "");
        assert_eq!(look_up("localhost", &["127.0.0.1"]), "127.0.0.1");
    }

    #[test]
    fn forbidden_addresses() {
        let is_forbidden = |url: &str| is_forbidden(&Url::parse(url).unwrap());
        for url in [
            "file:///etc/passwd",
            "chrome-extension://abc/page.html",
            "http://169.254.169.254/latest/meta-data/",
            // The same, written in other ways.
            "http://2852039166/",
            "http://0xa9fea9fe/",
            "http://[::ffff:169.254.169.254]/",
            "http://[fd00:ec2::254]/",
            "http://metadata.google.internal./",
        ] {
            assert!(is_forbidden(url), "{url}");
        }
        for url in [
            "https://example.com/",
            "http://localhost:3000/",
            "http://127.0.0.1:8080/",
            "http://192.168.1.1/",
            "about:blank",
            "data:text/plain,a",
        ] {
            assert!(!is_forbidden(url), "{url}");
        }
    }
}
