/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the browser's side of calls (WebRTC). Page processes have no sockets, so
//! the relay of `sanderling-calls` has them, and looks at each packet. This connects it to pages,
//! with two threads for each page that makes calls: one that takes its orders, and one that tells
//! it what came, as the thread of the relay must not wait for anybody.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use log::{error, warn};
use sanderling_calls::relay::{FromRelay, Options, Page, Relay, ToRelay};
use servo_base::generic_channel::{GenericCallback, GenericReceiver};
use servo_base::id::WebViewId;
use servo_url::ImmutableOrigin;
use url::Url;

/// A page needs one, and so does each frame in it that makes calls.
const MOST_PAGES: usize = 256;
const MOST_PAGES_IN_TAB: usize = 32;
/// Packets that wait until the page process takes them. They are lost beyond that.
const MOST_WAITING: usize = 4096;
/// No packet is longer, and no name.
const LONGEST: usize = 4096;
/// Both sides of a call ask each other every few seconds whether they are still there.
const QUIET: Duration = Duration::from_secs(30);
/// Stands for any server on the internet: an address that nobody has (RFC 5737).
const ANYWHERE: &str = "https://192.0.2.1/";

#[derive(Default)]
pub(crate) struct Calls {
    /// None before the first page needs it.
    relay: Option<Relay>,
    pages: Arc<Mutex<Vec<OpenPage>>>,
    /// Who uses a camera or a microphone now.
    capturing: HashSet<(WebViewId, ImmutableOrigin)>,
}

struct OpenPage {
    webview: WebViewId,
    origin: ImmutableOrigin,
    page: Arc<Page>,
    /// Its sockets close with this.
    orders: Arc<Orders>,
    heard: Arc<Mutex<Option<Instant>>>,
}

/// Where the orders of a page go, until it is over.
struct Orders(Mutex<Option<Arc<Page>>>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl Calls {
    fn relay(&mut self) -> Option<Relay> {
        if self.relay.is_none() {
            let options = Options {
                tls: net::calls::tls_config(),
                resolver: Some(Arc::new(net::calls::look_up)),
                may_connect: Some(Arc::new(net::calls::may_connect)),
                loopback_for_tests: false,
            };
            match Relay::start(options) {
                Ok(relay) => self.relay = Some(relay),
                Err(error) => error!("There cannot be any calls: {error}"),
            }
        }
        self.relay.clone()
    }

    /// A page wants to make calls. `origin` was checked.
    pub(crate) fn open(
        &mut self,
        webview: WebViewId,
        origin: ImmutableOrigin,
        orders: GenericReceiver<ToRelay>,
        events: GenericCallback<FromRelay>,
    ) {
        {
            let pages = lock(&self.pages);
            let in_tab = pages.iter().filter(|page| page.webview == webview).count();
            if pages.len() >= MOST_PAGES || in_tab >= MOST_PAGES_IN_TAB {
                warn!("Too many pages want to make calls");
                return;
            }
        }
        let Some(relay) = self.relay() else { return };
        let (sender, waiting) = sync_channel(MOST_WAITING);
        let lost = Arc::new(AtomicUsize::new(0));
        let heard = Arc::<Mutex<Option<Instant>>>::default();
        let page = Arc::new(relay.page(tell(sender.clone(), lost.clone(), heard.clone())));
        page.show_addresses(self.capturing.contains(&(webview, origin.clone())));
        let taker = Arc::new(Orders(Mutex::new(Some(page.clone()))));
        let url = Url::parse(&origin.ascii_serialization()).ok();
        lock(&self.pages).push(OpenPage { webview, origin, page, orders: taker.clone(), heard });

        let pages = self.pages.clone();
        let started = thread::Builder::new()
            .name("CallEvents".into())
            .spawn(move || pass_on(&waiting, &events))
            .and_then(|_| {
                let taker = taker.clone();
                thread::Builder::new().name("CallOrders".into()).spawn(move || {
                    taker.follow(&orders, url.as_ref(), &sender, &lost);
                    lock(&pages).retain(|page| !Arc::ptr_eq(&page.orders, &taker));
                })
            });
        if let Err(error) = started {
            error!("There cannot be any calls: {error}");
            lock(&self.pages).retain(|page| !Arc::ptr_eq(&page.orders, &taker));
        }
    }

    /// Whether pages of this origin use a camera or a microphone. Only then they get to know the
    /// addresses of this computer in the local network, as in Chrome.
    pub(crate) fn set_capturing(&mut self, webview: WebViewId, origin: &ImmutableOrigin, is: bool) {
        let who = (webview, origin.clone());
        if is {
            self.capturing.insert(who);
        } else {
            self.capturing.remove(&who);
        }
        for page in lock(&self.pages).iter() {
            if page.webview == webview && page.origin == *origin {
                page.page.show_addresses(is);
            }
        }
    }

    /// Whether something came lately for a page in this tab. A page that only has a connection, as
    /// many make one to look at the computer, hears nothing.
    pub(crate) fn is_in_call(&self, webview: WebViewId) -> bool {
        lock(&self.pages).iter().any(|page| {
            page.webview == webview && lock(&page.heard).is_some_and(|at| at.elapsed() < QUIET)
        })
    }

    pub(crate) fn close(&mut self, webview: WebViewId) {
        self.capturing.retain(|(known, _)| *known != webview);
        lock(&self.pages).retain(|page| {
            let stays = page.webview != webview;
            if !stays {
                // The thread still has the other end, until the page process closes it.
                *lock(&page.orders.0) = None;
            }
            stays
        });
    }
}

/// Runs on the thread of the relay. What there is no room for is lost.
fn tell(
    sender: SyncSender<FromRelay>,
    lost: Arc<AtomicUsize>,
    heard: Arc<Mutex<Option<Instant>>>,
) -> impl FnMut(FromRelay) + Send {
    move |event| {
        let length = match &event {
            FromRelay::Received { data, .. } => {
                *lock(&heard) = Some(Instant::now());
                data.len()
            },
            _ => 0,
        };
        if sender.try_send(event).is_err() {
            lost.fetch_add(length, Ordering::Relaxed);
        }
    }
}

fn pass_on(waiting: &Receiver<FromRelay>, events: &GenericCallback<FromRelay>) {
    while let Ok(event) = waiting.recv() {
        if events.send(event).is_err() {
            return;
        }
    }
}

impl Orders {
    fn follow(
        &self,
        orders: &GenericReceiver<ToRelay>,
        url: Option<&Url>,
        sender: &SyncSender<FromRelay>,
        lost: &AtomicUsize,
    ) {
        while let Ok(order) = orders.recv() {
            let Some(page) = lock(&self.0).clone() else { return };
            // The page never says that it has taken those.
            let bytes = lost.swap(0, Ordering::Relaxed);
            if bytes > 0 {
                page.send(ToRelay::Took { bytes });
            }
            let refused = match &order {
                ToRelay::Send { data, .. } if data.len() > LONGEST => continue,
                ToRelay::Resolve { name, .. } if name.len() > LONGEST => continue,
                ToRelay::Connect { tls: Some(name), .. } if name.len() > LONGEST => continue,
                ToRelay::Bind { socket, .. } | ToRelay::Connect { socket, .. } => {
                    Some(FromRelay::Gone { socket: *socket })
                },
                ToRelay::Resolve { query, .. } => {
                    Some(FromRelay::Resolved { query: *query, ips: Vec::new() })
                },
                _ => None,
            };
            if let Some(refused) = refused &&
                !may_go_directly(url)
            {
                let _ = sender.try_send(refused);
                continue;
            }
            page.send(order);
        }
    }
}

/// Packets of calls cannot go through a proxy yet. Around it, they would show the address of this
/// computer, which many use a proxy to hide.
fn may_go_directly(url: Option<&Url>) -> bool {
    let anywhere = Url::parse(ANYWHERE).expect("is one");
    let is_direct = url
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .into_iter()
        .chain([&anywhere])
        .all(net::calls::goes_directly);
    if !is_direct {
        warn!("A call has no way to the network, as a proxy is set, and calls cannot use it");
    }
    is_direct
}
