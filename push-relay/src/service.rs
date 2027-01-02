//! The part that runs on Cloudflare: [`main`] answers requests anywhere, and hands them to the
//! [`Mailbox`] of the browser they are for, which is in one place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use futures_channel::oneshot;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use serde::Deserialize;
use worker::*;

use crate::rules::{self, FromBrowser, No, Target, ToBrowser};

/// How long a browser has to say that it has a message, before the message is kept for later.
const MOST_ANSWER: Duration = Duration::from_secs(10);
/// A browser that has not been there for so long has to subscribe again.
const LONGEST_ABSENCE: Duration = Duration::from_secs(60 * 24 * 60 * 60);
/// The same for one without subscriptions: anybody can make up a browser.
const LONGEST_EMPTY: Duration = Duration::from_secs(24 * 60 * 60);

fn say_no(No(status, why): No) -> Result<Response> {
    Ok(Response::error(why, status)?)
}

fn now() -> u64 {
    Date::now().as_millis() / 1000
}

/// What the addresses are encrypted with.
fn address_key(env: &Env) -> Result<[u8; 32]> {
    let key = rules::decode(&env.secret("ADDRESS_KEY")?.to_string());
    key.and_then(|key| key.try_into().ok())
        .ok_or_else(|| "ADDRESS_KEY is wrong".into())
}

fn origin(env: &Env) -> Result<String> {
    Ok(env.var("ORIGIN")?.to_string())
}

#[event(fetch)]
async fn main(request: Request, env: Env, _: Context) -> Result<Response> {
    let path = request.path();
    match (request.method(), path.as_str()) {
        (Method::Get, "/browser") => connect(request, &env).await,
        (Method::Post, path) if path.starts_with("/m/") => {
            let address = path["/m/".len()..].to_owned();
            pass_on(request, &env, &address).await
        }
        (Method::Get, "/") => Response::ok("Passes push messages on to the browser Sanderling."),
        _ => Response::error("There is nothing here", 404),
    }
}

/// A browser opens its connection.
async fn connect(request: Request, env: &Env) -> Result<Response> {
    let headers = request.headers();
    if headers.get("Upgrade")?.as_deref() != Some("websocket") {
        return Response::error("This is for browsers", 426);
    }
    let place = headers.get("CF-Connecting-IP")?.unwrap_or_default();
    if !env.rate_limiter("CONNECTIONS")?.limit(place).await?.success {
        return Response::error("Too many connections", 429);
    }
    let authorization = headers.get("Authorization")?;
    let Some(browser) = authorization.as_deref().and_then(rules::browser) else {
        return Response::error("Who is there?", 401);
    };
    let name = rules::encode(&browser);
    // Its mailbox has no need for the secret.
    let headers = Headers::new();
    headers.set("Upgrade", "websocket")?;
    headers.set("X-Browser", &name)?;
    let mut init = RequestInit::new();
    init.with_headers(headers);
    let inner = Request::new_with_init("https://mailbox/", &init)?;
    mailbox(env, &name)?.fetch_with_request(inner).await
}

fn mailbox(env: &Env, name: &str) -> Result<Stub> {
    env.durable_object("MAILBOXES")?.get_by_name(name)
}

/// Stops soon after the longest that is allowed, whatever the sender says about the length.
async fn read_body(request: &mut Request) -> Result<Vec<u8>> {
    let mut body = vec![];
    if request.inner().body().is_none() {
        return Ok(body);
    }
    let mut parts = request.stream()?;
    while let Some(part) = parts.next().await {
        body.extend(part?);
        if body.len() > rules::MOST_BODY {
            break;
        }
    }
    Ok(body)
}

/// A website sends a message, [RFC 8030](https://www.rfc-editor.org/rfc/rfc8030#section-5).
async fn pass_on(mut request: Request, env: &Env, address: &str) -> Result<Response> {
    let origin = origin(env)?;
    let headers = request.headers();
    let get = |name: &str| headers.get(name).ok().flatten();
    let checked = (|| {
        let Some(target) = Target::open(address, &address_key(env).map_err(|_| No(500, ""))?)
        else {
            return Err(No(404, "there is no such address"));
        };
        let stay = rules::stay(get("TTL").as_deref())?;
        let topic = rules::topic(get("Topic").as_deref())?;
        let key = rules::sender(get("Authorization").as_deref(), &origin, now())?;
        Ok((target, stay, topic, key))
    })();
    let (target, stay, topic, key) = match checked {
        Ok(checked) => checked,
        Err(no) => return say_no(no),
    };
    let encoding = get("Content-Encoding");
    let body = read_body(&mut request).await?;
    if let Err(no) = rules::check_body(encoding.as_deref(), body.len()) {
        return say_no(no);
    }
    let headers = Headers::new();
    headers.set("X-Subscription", &rules::encode(&target.subscription))?;
    headers.set("X-Key", &rules::encode(&key))?;
    headers.set("X-Stay", &stay.to_string())?;
    headers.set("X-Topic", &topic)?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(rules::encode(&body).into()));
    let inner = Request::new_with_init("https://mailbox/", &init)?;
    let answer = mailbox(env, &rules::encode(&target.browser))?
        .fetch_with_request(inner)
        .await?;
    if answer.status_code() == 201 {
        let headers = answer.headers().clone();
        headers.set("TTL", &stay.to_string())?;
        // Nothing is there. The number would tell two sites that they have the same user.
        let mut name = [0; 16];
        getrandom::fill(&mut name).map_err(|error| error.to_string())?;
        headers.set(
            "Location",
            &format!("{origin}/sent/{}", rules::encode(&name)),
        )?;
        return Ok(answer.with_headers(headers));
    }
    Ok(answer)
}

/// What belongs to one browser: its subscriptions, the messages that wait, and its connection.
#[durable_object]
pub struct Mailbox {
    state: State,
    env: Env,
    sql: SqlStorage,
    /// Those that the browser has not confirmed yet.
    sent: RefCell<HashMap<i64, oneshot::Sender<()>>>,
    last_number: Cell<i64>,
    /// The minute, and how many messages came in it for each subscription. It starts again if
    /// Cloudflare puts this to sleep, which it only does when there is nothing to do. A limit for
    /// all together would tell two sites that they have the same user.
    busy: RefCell<(u64, HashMap<String, usize>)>,
}

#[derive(Deserialize)]
struct Waiting {
    number: i64,
    subscription: String,
    body: String,
}

#[derive(Deserialize)]
struct Subscription {
    id: String,
    key: String,
}

#[derive(Deserialize)]
struct Count {
    count: usize,
}

impl DurableObject for Mailbox {
    fn new(state: State, env: Env) -> Self {
        let sql = state.storage().sql();
        if let Ok(pair) = WebSocketRequestResponsePair::new("ping", "pong") {
            state.set_websocket_auto_response(&pair);
        }
        Self {
            state,
            env,
            sql,
            sent: RefCell::default(),
            last_number: Cell::default(),
            busy: RefCell::default(),
        }
    }

    async fn fetch(&self, mut request: Request) -> Result<Response> {
        let browser = request.headers().get("X-Browser")?;
        match browser {
            Some(browser) => self.open(&browser).await,
            None => self.take(&mut request).await,
        }
    }

    async fn websocket_message(
        &self,
        page: WebSocket,
        text: WebSocketIncomingMessage,
    ) -> Result<()> {
        let WebSocketIncomingMessage::String(text) = text else {
            return Ok(());
        };
        let Ok(message) = serde_json::from_str(&text) else {
            return page.close(Some(1007), Some("what?"));
        };
        match message {
            FromBrowser::Done(number) => match self.sent.borrow_mut().remove(&number) {
                Some(sender) => {
                    let _ = sender.send(());
                }
                None => {
                    self.sql
                        .exec("DELETE FROM messages WHERE number = ?", vec![number.into()])?;
                }
            },
            FromBrowser::Subscribe { id, key } => match self.subscribe(&page, &id, &key)? {
                Some(address) => {
                    self.set_alarm().await?;
                    say(
                        &page,
                        &ToBrowser::Subscribed {
                            id: &id,
                            address: &address,
                        },
                    )?;
                }
                None => say(&page, &ToBrowser::Refused { id: &id })?,
            },
            FromBrowser::Unsubscribe { id } => {
                self.sql.exec(
                    "DELETE FROM subscriptions WHERE id = ?",
                    vec![id.clone().into()],
                )?;
                self.sql.exec(
                    "DELETE FROM messages WHERE subscription = ?",
                    vec![id.into()],
                )?;
            }
        }
        Ok(())
    }

    async fn websocket_close(&self, page: WebSocket, _: usize, _: String, _: bool) -> Result<()> {
        let _ = page.close(Some(1000), Some(""));
        self.set_alarm().await
    }

    async fn websocket_error(&self, _: WebSocket, _: Error) -> Result<()> {
        self.set_alarm().await
    }

    /// The browser was not there for long, or still is.
    async fn alarm(&self) -> Result<Response> {
        let storage = self.state.storage();
        if self.state.get_websockets().is_empty() {
            storage.delete_all().await?;
        } else {
            self.set_alarm().await?;
        }
        Response::empty()
    }
}

fn say(browser: &WebSocket, message: &ToBrowser) -> Result<()> {
    browser.send_with_str(serde_json::to_string(message)?)
}

impl Mailbox {
    /// Nobody has one before the browser was there, so that wrong addresses cost nothing.
    fn has_tables(&self) -> Result<bool> {
        let query = "SELECT count(*) AS count FROM sqlite_master WHERE name = 'subscriptions'";
        Ok(self.sql.exec(query, None)?.one::<Count>()?.count > 0)
    }

    fn subscriptions(&self) -> Result<usize> {
        if !self.has_tables()? {
            return Ok(0);
        }
        let query = "SELECT count(*) AS count FROM subscriptions";
        Ok(self.sql.exec(query, None)?.one::<Count>()?.count)
    }

    /// The time of absence starts now.
    async fn set_alarm(&self) -> Result<()> {
        let longest = match self.subscriptions()? {
            0 => LONGEST_EMPTY,
            _ => LONGEST_ABSENCE,
        };
        self.state.storage().set_alarm(longest).await
    }

    async fn open(&self, browser: &str) -> Result<Response> {
        for query in [
            "CREATE TABLE IF NOT EXISTS subscriptions (id TEXT PRIMARY KEY, key TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS messages (number INTEGER PRIMARY KEY, \
             subscription TEXT NOT NULL, topic TEXT NOT NULL, ends INTEGER NOT NULL, \
             body TEXT NOT NULL)",
        ] {
            self.sql.exec(query, None)?;
        }
        // After a break of the network, the one before can still look alive.
        for old in self.state.get_websockets() {
            let _ = old.close(Some(4000), Some("there is a newer one"));
        }
        let pair = WebSocketPair::new()?;
        self.state.accept_web_socket(&pair.server);
        pair.server.serialize_attachment(browser)?;
        self.set_alarm().await?;

        let known: Vec<Subscription> = self
            .sql
            .exec("SELECT * FROM subscriptions", None)?
            .to_array()?;
        let known = known.into_iter().map(|one| one.id).collect();
        say(&pair.server, &ToBrowser::Known(known))?;
        self.forget_old()?;
        let waiting: Vec<Waiting> = self
            .sql
            .exec("SELECT * FROM messages ORDER BY number", None)?
            .to_array()?;
        for Waiting {
            number,
            subscription,
            body,
        } in &waiting
        {
            say(
                &pair.server,
                &ToBrowser::Message {
                    number: *number,
                    id: subscription,
                    body,
                },
            )?;
        }
        Response::from_websocket(pair.client)
    }

    fn forget_old(&self) -> Result<()> {
        let now = vec![(now() as i64).into()];
        self.sql.exec("DELETE FROM messages WHERE ends < ?", now)?;
        Ok(())
    }

    /// Gives the address for the site.
    fn subscribe(&self, page: &WebSocket, id: &str, key: &str) -> Result<Option<String>> {
        let browser = page.deserialize_attachment::<String>()?.unwrap_or_default();
        let browser = rules::decode(&browser).and_then(|name| name.try_into().ok());
        let key = rules::decode(key).filter(|key| rules::is_key(key));
        let (Some(browser), Some(subscription), Some(key)) =
            (browser, rules::subscription(id), key)
        else {
            return Ok(None);
        };
        if self.subscriptions()? >= rules::MOST_SUBSCRIPTIONS {
            return Ok(None);
        }
        self.sql.exec(
            "INSERT OR REPLACE INTO subscriptions VALUES (?, ?)",
            vec![
                rules::encode(&subscription).into(),
                rules::encode(&key).into(),
            ],
        )?;
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
        let address = Target {
            browser,
            subscription,
        }
        .seal(&address_key(&self.env)?, &nonce);
        Ok(Some(format!("{}/m/{address}", origin(&self.env)?)))
    }

    /// A message for the browser.
    async fn take(&self, request: &mut Request) -> Result<Response> {
        let gone = || say_no(No(410, "the site is not subscribed any more"));
        let headers = request.headers();
        let get = |name: &str| headers.get(name).map(Option::unwrap_or_default);
        let (id, key, topic) = (get("X-Subscription")?, get("X-Key")?, get("X-Topic")?);
        let stay: u64 = get("X-Stay")?.parse().unwrap_or(0);
        let body = request.text().await?;
        if !self.has_tables()? {
            return gone();
        }
        let query = "SELECT * FROM subscriptions WHERE id = ?";
        let found: Vec<Subscription> = self.sql.exec(query, vec![id.clone().into()])?.to_array()?;
        match found.first() {
            None => return gone(),
            Some(found) if found.key != key => {
                return say_no(No(403, "the signature is of another site"));
            }
            Some(_) => {}
        }
        let minute = now() / 60;
        let count = {
            let mut busy = self.busy.borrow_mut();
            if busy.0 != minute {
                *busy = (minute, HashMap::new());
            }
            let count = busy.1.entry(id.clone()).or_default();
            *count += 1;
            *count
        };
        if count > rules::MOST_A_MINUTE {
            return say_no(No(429, "there are too many messages"));
        }

        // Also unique after a sleep, and in order.
        let number = (self.last_number.get() + 1).max(Date::now().as_millis() as i64 * 1000);
        self.last_number.set(number);
        let created = || Ok(Response::empty()?.with_status(201));
        if let Some(browser) = self.state.get_websockets().last() {
            let (sender, done) = oneshot::channel();
            self.sent.borrow_mut().insert(number, sender);
            let message = ToBrowser::Message {
                number,
                id: &id,
                body: &body,
            };
            let is_done = say(browser, &message).is_ok()
                && matches!(
                    select(done, Delay::from(MOST_ANSWER)).await,
                    Either::Left((Ok(()), _))
                );
            self.sent.borrow_mut().remove(&number);
            if is_done {
                return created();
            }
        }
        if stay > 0 {
            self.keep(number, &id, &topic, stay, &body)?;
        }
        created()
    }

    fn keep(&self, number: i64, id: &str, topic: &str, stay: u64, body: &str) -> Result<()> {
        if !topic.is_empty() {
            let same = vec![id.into(), topic.into()];
            self.sql.exec(
                "DELETE FROM messages WHERE subscription = ? AND topic = ?",
                same,
            )?;
        }
        self.forget_old()?;
        let values = vec![
            number.into(),
            id.into(),
            topic.into(),
            ((now() + stay) as i64).into(),
            body.into(),
        ];
        self.sql
            .exec("INSERT INTO messages VALUES (?, ?, ?, ?, ?)", values)?;
        // The newest matter most.
        self.sql.exec(
            "DELETE FROM messages WHERE subscription = ? AND number NOT IN \
             (SELECT number FROM messages WHERE subscription = ? ORDER BY number DESC LIMIT ?)",
            vec![id.into(), id.into(), (rules::MOST_WAITING as i64).into()],
        )?;
        Ok(())
    }
}
