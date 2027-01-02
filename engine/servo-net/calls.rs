/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what calls (WebRTC) need of the network. Their sockets are elsewhere, in
//! `sanderling_calls::relay`, but the same rules hold for them.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use url::Url;

use crate::async_runtime::spawn_blocking_task;
use crate::connector::{CACertificates, CertificateErrorOverrideManager, TlsConfig, create_tls_config};
use crate::hosts::replace_host;
use crate::proxy::{self, Choice, Route};
use crate::request_filter::allowed_addresses;

static TLS: OnceLock<Arc<TlsConfig>> = OnceLock::new();
/// Whether only what the system trusts counts, as it should outside of tests.
static IS_STRICT: AtomicBool = AtomicBool::new(false);

/// Nobody can make an exception for the certificate of such a server.
pub(crate) fn use_certificates(certificates: CACertificates<'static>, ignores_errors: bool) {
    let is_strict = !ignores_errors && matches!(certificates, CACertificates::Default);
    let manager = CertificateErrorOverrideManager::new();
    TLS.get_or_init(|| {
        IS_STRICT.store(is_strict, Ordering::Release);
        Arc::new(create_tls_config(certificates, ignores_errors, manager))
    });
}

/// None before the network has started.
pub fn tls_config() -> Option<Arc<TlsConfig>> {
    TLS.get().cloned()
}

/// For secrets of the user. None also if certificates are not checked, or others count as well.
pub(crate) fn strict_tls_config() -> Option<Arc<TlsConfig>> {
    tls_config().filter(|_| IS_STRICT.load(Ordering::Acquire))
}

/// Finds the addresses of a server that a page has named, like for any request. Blocks.
pub fn look_up(host: &str) -> Vec<IpAddr> {
    let found = (&*replace_host(host), 1).to_socket_addrs();
    let allowed = found.and_then(|found| allowed_addresses(host, found));
    allowed.map_or_else(|_| Vec::new(), |allowed| allowed.iter().map(SocketAddr::ip).collect())
}

/// Whether a connection may go to this address, which can be one in the local network.
pub fn may_connect(to: SocketAddr) -> bool {
    allowed_addresses(&to.ip().to_string(), std::iter::once(to)).is_ok()
}

/// Whether nothing on the way to this address has to go through a proxy. Blocks, but not for ever:
/// what cannot be found out counts as a proxy.
pub fn goes_directly(url: &Url) -> bool {
    let is_direct = |routes: &[Route]| *routes == [Route::Direct];
    match proxy::choose(url) {
        Choice::Now(routes) => is_direct(&routes),
        Choice::Later(answer) => {
            spawn_blocking_task(answer).is_ok_and(|routes| is_direct(&routes))
        },
    }
}
