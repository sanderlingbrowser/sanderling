//! Push messages: a site's server reaches its service worker, also while no page of it is open. The
//! messages come through our relay (see push-relay/README.md), encrypted for this browser.
//!
//! There is only a connection while a site has a subscription. Private windows have none. Neither
//! the relay nor the sites are to be trusted here: what comes in is checked, a site needs the
//! permission for notifications, and the user sees something of every message.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use net_traits::service_workers::{PushMessage, ToWorkers, tell};
use sanderling_passkeys::{base64url, from_base64url};
use sanderling_push::{Keys, is_public_key, random};
use serde::{Deserialize, Serialize};
use servo::{
    Connection, ConnectionEvent, Downloader, EventLoopWaker, PushAct, PushAnswer,
    PushSubscriptionInfo,
};
use servo_base::generic_channel::GenericCallback;
use servo_url::{ImmutableOrigin, ServoUrl};
use url::Url;

/// Where the relay is, see `push-relay/`.
const RELAY: &str = "wss://push.sanderlingbrowser.com/browser";
/// Another one, for tests. If it is empty, sites see nothing of push messages.
const RELAY_VARIABLE: &str = "SANDERLING_PUSH_RELAY";

/// Of one site. Each of its service workers can have one.
const MOST_OF_SITE: usize = 10;
/// The first pages come first.
const START_AFTER: Duration = Duration::from_secs(5);
/// How long a site waits for its address.
const MOST_WAIT: Duration = Duration::from_secs(20);
/// Routers forget connections that are silent for longer.
const PING: Duration = Duration::from_secs(4 * 60);
const MOST_SILENCE: Duration = Duration::from_secs(30);
/// Between two tries. Doubles each time, up to the longest.
const PAUSE: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_secs(15 * 60);
/// After a connection that has lasted this long, the pauses are short again.
const GOOD_AFTER: Duration = Duration::from_secs(60);
/// The relay can send a message twice if the connection breaks in between.
const REMEMBERED: usize = 200;

/// What is kept on disk, encrypted like the cookies.
#[derive(Default, Deserialize, Serialize)]
struct Kept {
    /// What the relay knows this browser by. Another one as soon as there are no subscriptions.
    secret: Option<String>,
    subscriptions: Vec<Subscription>,
    /// Those that the relay does not know the end of yet.
    ended: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Subscription {
    /// What the relay calls it.
    id: String,
    scope: Url,
    address: String,
    server_key: String,
    private_key: String,
    secret: String,
}

impl Subscription {
    fn keys(&self) -> Option<Keys> {
        Keys::from_bytes(&from_base64url(&self.private_key)?, &from_base64url(&self.secret)?)
    }

    fn info(&self) -> Option<PushSubscriptionInfo> {
        let keys = self.keys()?;
        Some(PushSubscriptionInfo {
            endpoint: self.address.clone(),
            server_key: from_base64url(&self.server_key)?,
            public_key: keys.public(),
            secret: keys.secret().to_vec(),
        })
    }

    fn origin(&self) -> ImmutableOrigin {
        ImmutableOrigin::new(&self.scope)
    }
}

type Answer = Option<GenericCallback<PushAnswer>>;

/// A site waits for its address.
struct Wish {
    subscription: Subscription,
    answer: Answer,
    until: Instant,
    /// The connection that it was sent over.
    sent: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ToRelay<'a> {
    Subscribe { id: &'a str, key: &'a str },
    Unsubscribe { id: &'a str },
    Done(i64),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FromRelay {
    Known(Vec<String>),
    Subscribed { id: String, address: String },
    Refused { id: String },
    Message { number: i64, id: String, body: String },
}

enum News {
    /// From the connection with this number.
    Relay(u64, ConnectionEvent),
    /// The worker of this scope is done with a message. Before it, the site had shown so many
    /// notifications. False if there is no such worker.
    Done { scope: Url, shown: u64, is_there: bool },
}

struct Open {
    connection: Connection,
    number: u64,
    since: Instant,
    /// Whether the relay has said what it knows. It hears nothing before.
    is_ready: bool,
    ping_at: Instant,
    /// Until when it has to say something.
    until: Option<Instant>,
}

struct State {
    kept: Kept,
    wishes: Vec<Wish>,
    open: Option<Open>,
    last_connection: u64,
    /// When to try again, and how long to wait after that.
    next_try: Instant,
    last_try: Option<Instant>,
    pause: Duration,
    seen: VecDeque<i64>,
}

pub struct Push {
    relay: Option<Url>,
    /// None in private windows.
    path: Option<PathBuf>,
    downloader: Downloader,
    waker: Box<dyn EventLoopWaker>,
    sender: Sender<News>,
    news: Receiver<News>,
    state: RefCell<State>,
}

/// What [`Push`] has to know about the rest of the browser.
pub trait Around {
    fn is_allowed(&self, origin: &ImmutableOrigin) -> bool;
    /// How many notifications the service workers of a site have shown.
    fn shown(&self, origin: &ImmutableOrigin) -> u64;
    /// Whether the user sees a page of this site.
    fn is_visible(&self, origin: &ImmutableOrigin) -> bool;
    /// The site has got a message without showing anything.
    fn show_for(&self, scope: &Url);
}

/// Where the relay is, if there is one and this is no private window.
pub fn relay(is_private: bool) -> Option<Url> {
    let address = std::env::var(RELAY_VARIABLE).unwrap_or_else(|_| RELAY.to_owned());
    Url::parse(&address).ok().filter(|_| !is_private)
}

fn answer(to: &Answer, answer: PushAnswer) {
    if let Some(to) = to {
        let _ = to.send(answer);
    }
}

impl Push {
    pub fn new(
        relay: Option<Url>,
        path: Option<PathBuf>,
        downloader: Downloader,
        waker: Box<dyn EventLoopWaker>,
    ) -> Self {
        let read = path.as_deref().filter(|_| relay.is_some());
        let kept = read.and_then(sanderling_vault::read_json).unwrap_or_default();
        let (sender, news) = channel();
        Self {
            relay: relay.filter(|_| path.is_some()),
            path,
            downloader,
            waker,
            sender,
            news,
            state: RefCell::new(State {
                kept,
                wishes: Vec::new(),
                open: None,
                last_connection: 0,
                next_try: Instant::now() + START_AFTER,
                last_try: None,
                pause: PAUSE,
                seen: VecDeque::new(),
            }),
        }
    }

    /// A site wants something for the service worker of this scope.
    pub fn ask(&self, scope: Url, act: PushAct, to: Answer, is_allowed: bool) {
        let mut state = self.state.borrow_mut();
        match act {
            PushAct::Find => {
                let own = state.of(&scope).filter(|_| is_allowed).and_then(Subscription::info);
                answer(&to, PushAnswer::Subscription(own));
            }
            PushAct::Unsubscribe => {
                let was_there = state.end(|subscription| subscription.scope == scope);
                self.keep(&state, was_there);
                answer(&to, PushAnswer::Ended(was_there));
                self.waker.wake();
            }
            PushAct::Subscribe(_) if !is_allowed || self.relay.is_none() => {
                answer(&to, PushAnswer::NotAllowed);
            }
            PushAct::Subscribe(key) => {
                match state.wish(scope, &key) {
                    Ok(subscription) => {
                        let now = Instant::now();
                        // The site should not wait for the end of a long pause.
                        let soon = state.last_try.map_or(now, |last| now.max(last + PAUSE));
                        state.next_try = state.next_try.min(soon);
                        let until = now + MOST_WAIT;
                        state.wishes.push(Wish { subscription, answer: to, until, sent: None });
                    }
                    Err(now) => answer(&to, now),
                }
                self.waker.wake();
            }
        }
    }

    fn keep(&self, state: &State, has_changed: bool) {
        if has_changed && let Some(path) = &self.path {
            sanderling_vault::write_json(path, &state.kept);
        }
    }

    /// Call this when the user has taken back a permission.
    pub fn permissions_changed(&self, around: &dyn Around) {
        let mut state = self.state.borrow_mut();
        let has_ended = state.end(|subscription| !around.is_allowed(&subscription.origin()));
        self.keep(&state, has_ended);
    }

    /// Takes in what has happened, and keeps the connection. Returns when to call this again.
    pub fn tick(&self, around: &dyn Around) -> Option<Instant> {
        self.relay.as_ref()?;
        let mut state = self.state.borrow_mut();
        let mut has_changed = false;
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Relay(number, event) => {
                    if state.open.as_ref().is_some_and(|open| open.number == number) {
                        has_changed |= self.hear(&mut state, event, around);
                    }
                }
                News::Done { scope, is_there: false, .. } => {
                    has_changed |= state.end(|subscription| subscription.scope == scope);
                }
                News::Done { scope, shown, .. } => {
                    let origin = ImmutableOrigin::new(&scope);
                    if around.is_allowed(&origin)
                        && around.shown(&origin) == shown
                        && !around.is_visible(&origin)
                    {
                        around.show_for(&scope);
                    }
                }
            }
        }
        let now = Instant::now();
        for wish in state.wishes.extract_if(.., |wish| wish.until <= now) {
            answer(&wish.answer, PushAnswer::Failed);
        }
        if state.open.is_none() {
            // The permissions can be others than when the browser ran last.
            has_changed |= state.end(|one| !around.is_allowed(&one.origin()));
        }
        let next = self.look_after_connection(&mut state, now);
        has_changed |= state.send_waiting();
        if state.is_idle() {
            state.open = None;
            // Next time, nobody can tell that it is the same browser.
            has_changed |= state.kept.secret.take().is_some();
        }
        self.keep(&state, has_changed);
        next.into_iter().chain(state.wishes.iter().map(|wish| wish.until)).min()
    }

    fn look_after_connection(&self, state: &mut State, now: Instant) -> Option<Instant> {
        if state.is_idle() {
            return None;
        }
        if let Some(open) = &mut state.open {
            if open.until.is_some_and(|until| until <= now) {
                state.lose(now);
            } else if open.is_ready && open.until.is_none() && open.ping_at <= now {
                open.connection.send("ping".into());
                open.until = Some(now + MOST_SILENCE);
            }
        }
        if state.open.is_none() && state.next_try <= now {
            self.connect(state, now);
        }
        match &state.open {
            Some(open) => Some(open.until.unwrap_or(open.ping_at)),
            None => Some(state.next_try),
        }
    }

    fn connect(&self, state: &mut State, now: Instant) {
        state.last_try = Some(now);
        let secret = state.kept.secret.clone().or_else(|| Some(base64url(&random::<32>()?)));
        let connection = (|| {
            let secret = secret?;
            let mut address = self.relay.clone()?;
            address.set_username("browser").ok()?;
            address.set_password(Some(&secret)).ok()?;
            state.last_connection += 1;
            let number = state.last_connection;
            let (sender, waker) = (self.sender.clone(), self.waker.clone_box());
            let connection = self.downloader.listen_to(address, move |event| {
                let _ = sender.send(News::Relay(number, event));
                waker.wake();
            })?;
            Some((secret, number, connection))
        })();
        let Some((secret, number, connection)) = connection else {
            return state.lose(now);
        };
        if state.kept.secret.is_none() {
            state.kept.secret = Some(secret);
            self.keep(state, true);
        }
        state.open = Some(Open {
            connection,
            number,
            since: now,
            is_ready: false,
            ping_at: now + PING,
            until: Some(now + MOST_SILENCE),
        });
    }

    /// Returns whether something has changed that is kept.
    fn hear(&self, state: &mut State, event: ConnectionEvent, around: &dyn Around) -> bool {
        let now = Instant::now();
        let text = match event {
            ConnectionEvent::Open => return false,
            ConnectionEvent::Closed => {
                state.lose(now);
                return false;
            }
            ConnectionEvent::Text(text) => text,
        };
        if let Some(open) = &mut state.open {
            open.ping_at = now + PING;
            open.until = (!open.is_ready).then_some(now + MOST_SILENCE);
        }
        if text == "pong" {
            return false;
        }
        match serde_json::from_str(&text) {
            Ok(FromRelay::Known(known)) => state.compare(&known),
            Ok(FromRelay::Subscribed { id, address }) => state.is_subscribed(&id, address, around),
            Ok(FromRelay::Refused { id }) => {
                for wish in state.wishes.extract_if(.., |wish| wish.subscription.id == id) {
                    answer(&wish.answer, PushAnswer::Failed);
                }
                false
            }
            Ok(FromRelay::Message { number, id, body }) => {
                state.send(&ToRelay::Done(number));
                if state.is_new(number) {
                    self.pass_on(state, &id, &body, around);
                }
                false
            }
            Err(error) => {
                eprintln!("sanderling: the relay for push messages has said something strange: {error}");
                false
            }
        }
    }

    fn pass_on(&self, state: &State, id: &str, body: &str, around: &dyn Around) {
        let mut all = state.kept.subscriptions.iter();
        let Some(subscription) = all.find(|subscription| subscription.id == id) else {
            return;
        };
        let origin = subscription.origin();
        if !around.is_allowed(&origin) {
            return;
        }
        let data = if body.is_empty() {
            None
        } else {
            let keys = subscription.keys();
            let text = from_base64url(body).and_then(|body| keys?.decrypt(&body));
            let Some(text) = text else {
                return eprintln!("sanderling: a push message could not be decrypted");
            };
            Some(text)
        };
        let (sender, waker) = (self.sender.clone(), self.waker.clone_box());
        let (scope, shown) = (subscription.scope.clone(), around.shown(&origin));
        tell(ToWorkers::Push(PushMessage {
            scope: ServoUrl::from_url(scope.clone()),
            data,
            done: Box::new(move |is_there| {
                let _ = sender.send(News::Done { scope, shown, is_there });
                waker.wake();
            }),
        }));
    }
}

impl State {
    fn of(&self, scope: &Url) -> Option<&Subscription> {
        self.kept.subscriptions.iter().find(|subscription| subscription.scope == *scope)
    }

    /// Whether there is no need for a connection.
    fn is_idle(&self) -> bool {
        self.kept.subscriptions.is_empty() && self.kept.ended.is_empty() && self.wishes.is_empty()
    }

    /// What is to become a subscription, or the answer if there is nothing more to do.
    fn wish(&self, scope: Url, key: &[u8]) -> Result<Subscription, PushAnswer> {
        if !is_public_key(key) {
            return Err(PushAnswer::Failed);
        }
        let server_key = base64url(key);
        if let Some(own) = self.of(&scope) {
            return Err(match own.server_key == server_key {
                true => PushAnswer::Subscription(own.info()),
                false => PushAnswer::HasOtherKey,
            });
        }
        let origin = scope.origin();
        let wished = self.wishes.iter().map(|wish| &wish.subscription);
        let all = self.kept.subscriptions.iter().chain(wished);
        if all.filter(|other| other.scope.origin() == origin).count() >= MOST_OF_SITE {
            return Err(PushAnswer::Failed);
        }
        let keys = Keys::new().zip(random::<16>());
        let (keys, id) = keys.ok_or(PushAnswer::Failed)?;
        Ok(Subscription {
            id: base64url(&id),
            scope,
            address: String::new(),
            server_key,
            private_key: base64url(&keys.private()),
            secret: base64url(keys.secret()),
        })
    }

    /// Ends subscriptions, also those that are only wished for. Returns whether there was one.
    fn end(&mut self, is_over: impl Fn(&Subscription) -> bool) -> bool {
        let over = self.kept.subscriptions.extract_if(.., |one| is_over(one));
        let mut ids: Vec<_> = over.map(|one| one.id).collect();
        for wish in self.wishes.extract_if(.., |wish| is_over(&wish.subscription)) {
            answer(&wish.answer, PushAnswer::Failed);
            if wish.sent.is_some() {
                ids.push(wish.subscription.id);
            }
        }
        let has_ended = !ids.is_empty();
        self.kept.ended.append(&mut ids);
        has_ended
    }

    fn send(&self, message: &ToRelay) {
        if let Some(open) = &self.open
            && let Ok(text) = serde_json::to_string(message)
        {
            open.connection.send(text);
        }
    }

    /// Tells the relay what it does not know yet. Returns whether something has changed that is
    /// kept.
    fn send_waiting(&mut self) -> bool {
        let Some(number) = self.open.as_ref().filter(|open| open.is_ready).map(|open| open.number)
        else {
            return false;
        };
        let ended = std::mem::take(&mut self.kept.ended);
        ended.iter().for_each(|id| self.send(&ToRelay::Unsubscribe { id }));
        let mut wishes = std::mem::take(&mut self.wishes);
        for wish in wishes.iter_mut().filter(|wish| wish.sent != Some(number)) {
            wish.sent = Some(number);
            let Subscription { id, server_key, .. } = &wish.subscription;
            self.send(&ToRelay::Subscribe { id, key: server_key });
        }
        self.wishes = wishes;
        !ended.is_empty()
    }

    /// The connection is gone, or could not be opened.
    fn lose(&mut self, now: Instant) {
        let open = self.open.take();
        if open.is_some_and(|open| open.is_ready && open.since + GOOD_AFTER <= now) {
            self.pause = PAUSE;
        }
        // Not all browsers at the same moment after the relay was away.
        let part = random::<1>().map_or(0, |[byte]| u32::from(byte));
        self.next_try = now + self.pause / 2 + self.pause * part / 512;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
    }

    /// The first thing that the relay says. Returns whether something has changed that is kept.
    fn compare(&mut self, known: &[String]) -> bool {
        if let Some(open) = &mut self.open {
            open.is_ready = true;
            open.until = None;
        }
        let own = &self.kept.subscriptions;
        for id in known.iter().filter(|id| !own.iter().any(|one| one.id == **id)) {
            self.send(&ToRelay::Unsubscribe { id });
        }
        let had_ended = !std::mem::take(&mut self.kept.ended).is_empty();
        // The browser was away for so long that the relay has forgotten them. The sites ask for new
        // ones when they are opened again.
        let before = self.kept.subscriptions.len();
        self.kept.subscriptions.retain(|one| known.contains(&one.id));
        before != self.kept.subscriptions.len() || had_ended
    }

    fn is_subscribed(&mut self, id: &str, address: String, around: &dyn Around) -> bool {
        let wish = self.wishes.iter().position(|wish| wish.subscription.id == id);
        let Some(wish) = wish.map(|wish| self.wishes.remove(wish)) else {
            // The site did not wait for so long, or does not want it any more.
            if !self.kept.subscriptions.iter().any(|one| one.id == id) {
                self.kept.ended.push(id.to_owned());
            }
            return true;
        };
        // The user can have changed their mind.
        let is_allowed = around.is_allowed(&wish.subscription.origin());
        if !is_allowed || Url::parse(&address).is_err() {
            self.kept.ended.push(id.to_owned());
            answer(&wish.answer, if is_allowed { PushAnswer::Failed } else { PushAnswer::NotAllowed });
            return true;
        }
        let subscription = Subscription { address, ..wish.subscription };
        // The same site can have asked twice at once.
        if let Some(own) = self.of(&subscription.scope) {
            answer(&wish.answer, match own.server_key == subscription.server_key {
                true => PushAnswer::Subscription(own.info()),
                false => PushAnswer::HasOtherKey,
            });
            self.kept.ended.push(id.to_owned());
            return true;
        }
        answer(&wish.answer, PushAnswer::Subscription(subscription.info()));
        self.kept.subscriptions.push(subscription);
        true
    }

    fn is_new(&mut self, number: i64) -> bool {
        if self.seen.contains(&number) {
            return false;
        }
        self.seen.push_back(number);
        if self.seen.len() > REMEMBERED {
            self.seen.pop_front();
        }
        true
    }
}
