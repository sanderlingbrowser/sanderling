/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: connects to a site a moment before it is needed, and not more often than needed.
//!
//! Nothing is sent over an early connection until there is a request that takes it.
//!
//! hyper starts a connection for each request that finds none, and learns only then that the server
//! speaks HTTP/2, where one connection serves all. A page with 200 images made 200 connections. So
//! the first one goes ahead here, and the others wait to see what it finds.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::Uri;
use http::uri::{Authority, Scheme};
use log::debug;
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tower::Service;
use url::{Position, Url};

use crate::async_runtime::{spawn_task, spawn_task_with_handle};
use crate::connector::{InstrumentedConnector, InstrumentedStream, Network, ProxyConnector};
use crate::proxy::{self, Choice, Routes};

type HttpsConnector = InstrumentedConnector<ProxyConnector>;
type HttpsStream = InstrumentedStream<<ProxyConnector as Service<Uri>>::Response>;
type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Connecting = JoinHandle<Result<HttpsStream, BoxError>>;
type Site = (Scheme, Authority);

/// Servers close connections on which nothing happens, so do not keep one for long.
const LIFETIME: Duration = Duration::from_secs(8);

/// How long hyper may take to pass a new HTTP/2 connection on to all requests that wait for it. If
/// one asks for a connection later than that, the last one is of no use to it any more.
const HAND_OVER: Duration = Duration::from_secs(1);

/// How long hyper keeps a connection on which nothing happens, at most.
const IDLE: Duration = Duration::from_secs(90);

/// Servers that nearly always send on to another one: the stylesheets of Google Fonts, which a
/// large part of all sites use, name files on a second server. Pages only ask for those after their
/// first layout, and would wait for that connection before their text can show.
const COMPANIONS: [(&str, &str); 1] = [("fonts.googleapis.com", "https://fonts.gstatic.com")];

/// The connections for everything but private pages.
static PUBLIC: OnceLock<Arc<Network>> = OnceLock::new();

pub(crate) fn make_public(clients: &Arc<Network>) {
    let _ = PUBLIC.set(clients.clone());
}

/// Connects with [`HttpsConnector`], or hands out a connection that was started early.
#[derive(Clone)]
pub struct EarlyConnector {
    inner: HttpsConnector,
    routes: Routes,
    is_apart: bool,
    early: Arc<Mutex<HashMap<Site, (Instant, Connecting)>>>,
    servers: Arc<Mutex<HashMap<Site, Server>>>,
}

/// What is known about a server.
#[derive(Default)]
struct Server {
    /// Requests that wait for the connection that is being made, if there is one.
    connecting: Option<Arc<Notify>>,
    /// It needs a connection for each request that runs at the same time.
    is_http1: bool,
    /// When the last HTTP/2 connection was made.
    connected: Option<Instant>,
    /// When it could not be reached.
    failed: Option<Instant>,
}

/// What a request for a connection has to do.
enum Turn {
    Connect(Option<Leader>),
    WaitFor(Arc<Notify>),
    /// There is an HTTP/2 connection, which hyper is about to hand out.
    HandOver(Duration),
}

/// Lets the others go on when it is dropped.
struct Leader {
    servers: Arc<Mutex<HashMap<Site, Server>>>,
    site: Site,
}

impl Leader {
    fn finish(&self, result: &Result<HttpsStream, BoxError>) {
        let mut servers = self.servers.lock();
        let server = servers.entry(self.site.clone()).or_default();
        match result {
            Ok(stream) => {
                server.is_http1 = !stream.is_http2();
                server.connected = stream.is_http2().then(Instant::now);
                server.failed = None;
            },
            Err(_) => server.failed = Some(Instant::now()),
        }
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        if let Some(server) = self.servers.lock().get_mut(&self.site) &&
            let Some(waiting) = server.connecting.take()
        {
            waiting.notify_waiters();
        }
    }
}

#[derive(Debug)]
struct NotNeeded;

impl std::fmt::Display for NotNeeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Another connection is used instead")
    }
}

impl std::error::Error for NotNeeded {}

impl EarlyConnector {
    pub(crate) fn new(inner: HttpsConnector, routes: Routes, is_apart: bool) -> Self {
        Self {
            inner,
            routes,
            is_apart,
            early: Arc::default(),
            servers: Arc::default(),
        }
    }

    fn turn(&self, site: &Site, since: Instant) -> Turn {
        let mut servers = self.servers.lock();
        let server = servers.entry(site.clone()).or_default();
        if server.is_http1 || server.failed.is_some_and(|failed| failed >= since) {
            return Turn::Connect(None);
        }
        if let Some(waiting) = &server.connecting {
            return Turn::WaitFor(waiting.clone());
        }
        if let Some(age) = server.connected.map(|connected| connected.elapsed()) &&
            age < HAND_OVER
        {
            return Turn::HandOver(HAND_OVER - age);
        }
        server.connecting = Some(Arc::default());
        Turn::Connect(Some(Leader {
            servers: self.servers.clone(),
            site: site.clone(),
        }))
    }

    /// Returns once this request may connect.
    async fn wait_for_turn(&self, site: &Site) -> Result<Option<Leader>, NotNeeded> {
        let since = Instant::now();
        loop {
            match self.turn(site, since) {
                Turn::Connect(leader) => return Ok(leader),
                Turn::WaitFor(waiting) => {
                    let notified = waiting.notified();
                    // It may have finished before `notified` was there.
                    if matches!(self.turn(site, since), Turn::WaitFor(ref now) if Arc::ptr_eq(now, &waiting))
                    {
                        notified.await;
                    }
                },
                // hyper drops this request for a connection when it has a better one, or lets it
                // run on without a use for it.
                Turn::HandOver(remaining) => {
                    sleep(remaining).await;
                    return Err(NotNeeded);
                },
            }
        }
    }

    /// Whether there likely is a connection, or will be soon.
    fn is_connected(&self, site: &Site) -> bool {
        self.servers.lock().get(site).is_some_and(|server| {
            let connected = server.connected;
            server.connecting.is_some() || connected.is_some_and(|since| since.elapsed() < IDLE)
        })
    }

    /// With `unless_connected` it does nothing if there likely is a connection.
    pub(crate) fn prepare_if(&self, uri: Uri, unless_connected: bool) {
        let is_connected = || site(&uri).is_some_and(|site| self.is_connected(&site));
        if !unless_connected || !is_connected() {
            self.prepare(uri);
        }
    }

    fn prepare(&self, uri: Uri) {
        let Some(site) = site(&uri) else { return };
        let mut early = self.early.lock();
        early.retain(|_, (since, connecting)| {
            let is_fresh = since.elapsed() < LIFETIME;
            if !is_fresh {
                connecting.abort();
            }
            is_fresh
        });
        if early.contains_key(&site) {
            return;
        }
        let connecting = self.inner.clone().call(uri);
        let handle = spawn_task_with_handle(connecting);
        early.insert(site, (Instant::now(), handle));
    }
}

impl Service<Uri> for EarlyConnector {
    type Error = BoxError;
    type Future = std::pin::Pin<Box<dyn Future<Output = Result<HttpsStream, BoxError>> + Send>>;
    type Response = HttpsStream;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        // In another process, there is nobody to ask for the way. The browser sees to it there.
        if !self.is_apart &&
            let Some(companion) = companion(&uri, &self.routes)
        {
            self.prepare_if(companion, true);
        }
        let mut this = self.clone();
        Box::pin(async move {
            let site = site(&uri);
            let leader = match &site {
                Some(site) if site.0 == Scheme::HTTPS => this.wait_for_turn(site).await?,
                _ => None,
            };
            let early = site.and_then(|site| this.early.lock().remove(&site));
            let result = if let Some((since, connecting)) = early &&
                since.elapsed() < LIFETIME &&
                let Ok(Ok(stream)) = connecting.await
            {
                debug!("Using an early connection to {uri}");
                Ok(stream)
            } else {
                this.inner.call(uri).await
            };
            if let Some(leader) = leader {
                leader.finish(&result);
            }
            result
        })
    }
}

/// The server that is needed after this one, if the same way leads there.
pub(crate) fn companion(uri: &Uri, routes: &Routes) -> Option<Uri> {
    let (_, companion) = COMPANIONS
        .iter()
        .find(|(host, _)| uri.host() == Some(host))?;
    let url = Url::parse(companion).ok()?;
    let is_same_way = matches!(proxy::choose(&url), Choice::Now(ref other) if other == routes);
    is_same_way.then(|| url[..Position::BeforePath].parse().ok())?
}

fn site(uri: &Uri) -> Option<Site> {
    Some((uri.scheme()?.clone(), uri.authority()?.clone()))
}

/// Starts connecting to the site of an address that is likely to be opened next, unless there is a
/// connection already. Does nothing before Servo has started.
pub fn preconnect(url: &Url) {
    let Some(clients) = PUBLIC.get() else {
        return;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return;
    }
    let Ok(uri) = url[..Position::BeforePath].parse::<Uri>() else {
        return;
    };
    match proxy::choose(url) {
        Choice::Now(routes) => clients.prepare(&routes, uri, false),
        // It may take a script to say which proxy.
        Choice::Later(routes) => spawn_task(async move {
            if let Ok(routes) = routes.await {
                clients.prepare(&routes, uri, false);
            }
        }),
    }
}
