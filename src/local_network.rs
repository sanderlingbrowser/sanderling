//! Keeps sites on the internet from reaching this computer and the network around it, such as a
//! router or a printer. Browsers are the usual way in there for an attacker outside.
//!
//! What the user opens may be anywhere, and a page there may use everything. A page on the internet
//! can still lead to a local address as a whole page, which is how programs finish a sign-in in the
//! browser, but cannot load anything from there or send anything there behind the user's back.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use net_traits::request::{Destination, Origin, Request};
use url::{Host, Url};

use crate::extensions::SCHEME;

/// What is known about the names of hosts.
#[derive(Default)]
pub struct LocalNetwork {
    names: Mutex<HashMap<String, Standing>>,
    /// The sites that may reach the local network anyway, such as `example.com`.
    allowed_on: OnceLock<Vec<String>>,
}

/// Where the name of a host leads. One that has led to the internet does not lead into the local
/// network after that, until the browser starts again. Sites would get at what is there that way
/// ("DNS rebinding").
#[derive(Clone, Copy, Debug, PartialEq)]
enum Standing {
    /// Opened as a page, or used by one in the local network, so either is fine.
    Open,
    Local,
    Public,
}

impl LocalNetwork {
    /// `sites` may reach the local network. The proxies are where all requests go, if there are
    /// any. They are often in the local network.
    pub fn set_up(&self, sites: &[String], proxies: &[&str]) {
        let sites = sites.iter().map(|site| name_of(site)).collect();
        // This can only fail the second time, and there is one list.
        let _ = self.allowed_on.set(sites);
        for proxy in proxies.iter().filter_map(|proxy| Url::parse(proxy).ok()) {
            self.allow(proxy.host_str().unwrap_or_default());
        }
    }

    /// Lets this name lead into the local network, unless it is known to be on the internet.
    pub fn allow(&self, host: &str) {
        self.names()
            .entry(name_of(host))
            .or_insert(Standing::Open);
    }

    /// Whether a page may ask for this address, as far as it is known where that is.
    /// `check_addresses` does the rest.
    pub fn may_ask(&self, request: &Request) -> bool {
        let url = request.current_url();
        // A redirect comes from the address before.
        let before = request.url_list.iter().rev().nth(1);
        let is_from_local = match before {
            Some(before) => self.is_local(before.as_url()),
            None => self.is_from_local(request),
        };
        self.may_reach(request, is_from_local, url.as_url())
    }

    /// The same for an address that takes the place of the one that is asked for.
    pub fn may_go(&self, request: &Request, url: &Url) -> bool {
        self.may_reach(request, self.is_from_local(request), url)
    }

    fn may_reach(&self, request: &Request, is_from_local: bool, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return true;
        }
        if is_from_local || request.destination == Destination::Document {
            if let Some(host) = url.host_str() {
                self.allow(host);
            }
            return true;
        }
        !self.is_local(url)
    }

    fn is_from_local(&self, request: &Request) -> bool {
        let origin = match (&request.origin, &request.client) {
            (Origin::Origin(origin), _) => origin,
            (Origin::Client, Some(client)) => match &client.origin {
                Origin::Origin(origin) => origin,
                Origin::Client => return false,
            },
            (Origin::Client, None) => return false,
        };
        // Extensions have permissions for this. The other one is a file that the user has opened.
        if origin.scheme() == Some(SCHEME) || origin.is_file_origin() {
            return true;
        }
        origin
            .host()
            .is_some_and(|host| self.is_local_host(host) || self.is_allowed_on(&host.to_string()))
    }

    fn is_allowed_on(&self, host: &str) -> bool {
        let host = name_of(host);
        let mut sites = self.allowed_on.get().into_iter().flatten();
        sites.any(|site| {
            host.strip_suffix(site.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }

    fn is_local(&self, url: &Url) -> bool {
        url.host()
            .is_some_and(|host| self.is_local_host(&host.to_owned()))
    }

    fn is_local_host(&self, host: &Host) -> bool {
        match host {
            Host::Ipv4(address) => is_local((*address).into()),
            Host::Ipv6(address) => is_local((*address).into()),
            Host::Domain(name) => {
                is_localhost(name) || self.names().get(&name_of(name)) == Some(&Standing::Local)
            }
        }
    }

    /// Takes out the addresses that a name may not lead to.
    pub fn check_addresses(&self, host: &str, addresses: &mut Vec<SocketAddr>) {
        if is_localhost(host) {
            return;
        }
        let mut names = self.names();
        let standing = names.get(&name_of(host)).copied();
        let has_public = addresses.iter().any(|address| !is_local(address.ip()));
        if has_public || !matches!(standing, Some(Standing::Open | Standing::Local)) {
            addresses.retain(|address| !is_local(address.ip()));
        }
        if !addresses.is_empty() {
            let standing = if has_public {
                Standing::Public
            } else {
                Standing::Local
            };
            names.insert(name_of(host), standing);
        }
    }

    fn names(&self) -> MutexGuard<'_, HashMap<String, Standing>> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn name_of(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

pub fn is_localhost(host: &str) -> bool {
    let name = name_of(host);
    name == "localhost" || name.ends_with(".localhost")
}

/// Whether an address is of this computer or the network around it.
pub fn is_local(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_broadcast()
                || address.is_multicast()
                || first == 0
                // Networks of providers, and private ones such as Tailscale's.
                || (first == 100 && (64..128).contains(&second))
        }
        IpAddr::V6(address) => {
            address.is_loopback()
                || address.is_unspecified()
                || address.is_unique_local()
                || address.is_unicast_link_local()
                || address.is_multicast()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let network = LocalNetwork::default();
        let look_up = |host: &str, addresses: &[&str]| {
            let mut addresses: Vec<SocketAddr> = addresses
                .iter()
                .map(|address| SocketAddr::new(address.parse().unwrap(), 80))
                .collect();
            network.check_addresses(host, &mut addresses);
            let left: Vec<_> = addresses
                .iter()
                .map(|address| address.ip().to_string())
                .collect();
            left.join(" ")
        };
        network.allow("nas.test");
        network.allow("evil.test");
        assert_eq!(look_up("nas.test", &["192.168.0.2"]), "192.168.0.2");
        assert!(network.is_local(&Url::parse("http://NAS.test./").unwrap()));
        // No one has opened this one.
        assert_eq!(look_up("other.test", &["127.0.0.1", "10.0.0.1"]), "");
        // On the internet at first, and then all of a sudden on this computer.
        assert_eq!(look_up("evil.test", &["10.0.0.1", "1.1.1.1"]), "1.1.1.1");
        assert_eq!(look_up("evil.test", &["127.0.0.1"]), "");
        network.allow("evil.test");
        assert_eq!(look_up("evil.test", &["::ffff:127.0.0.1"]), "");
        assert_eq!(look_up("localhost", &["127.0.0.1"]), "127.0.0.1");
    }
}
