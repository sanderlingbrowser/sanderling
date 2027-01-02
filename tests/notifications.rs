//! Notifications of websites in the real program, with a desktop that only this test knows. It needs
//! Xvfb and `dbus-daemon`, and is left out without them:
//! `cargo test --release --test notifications -- --ignored`.
//!
//! `SANDERLING_PROGRAM` is a browser to test in place of the one that was built with this.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_passkeys::{base64url, from_base64url};
use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::handshake::server::{Request, Response};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::wrapper::ConnectionExt as _;
use zbus::blocking::{Connection, connection};
use zbus::zvariant::OwnedValue;

const TIMEOUT: Duration = Duration::from_secs(20);
const PATH: &str = "/org/freedesktop/Notifications";
const NAME: &str = "org.freedesktop.Notifications";

/// For the page that waits until it may end its worker.
static GONE: AtomicBool = AtomicBool::new(false);

const PAGE: &str = "<!DOCTYPE html><title>Mail</title><script>
    const say = text => fetch('/say', { method: 'POST', body: text });
    const query = new URLSearchParams(location.search);
    const watch = (name, notification) => {
        for (const type of ['show', 'click', 'close', 'error'])
            notification.addEventListener(type, () => say(name + ' ' + type));
        return notification;
    };
    (async () => { SCRIPT })().catch(error => say('failed ' + error));
</script>";

/// Says what it gets, and opens or shows a page.
const WORKER: &str = "
    const say = text => fetch('/say', { method: 'POST', body: text });
    oninstall = () => skipWaiting();
    onactivate = event => event.waitUntil(clients.claim());
    onmessage = event => event.data === 'may' ? say('worker may ' + Notification.permission) : event.waitUntil(
        clients.openWindow('/?never').catch(error => say('without click ' + error.name)));
    onpush = event => event.waitUntil((async () => {
        await say('push ' + (event.data ? event.data.text() : 'without text'));
        if (event.data && event.data.text() !== 'quiet')
            await registration.showNotification(event.data.json().title, { tag: 'push' });
    })());
    onnotificationclose = event => event.waitUntil(say('closed ' + event.notification.tag));
    onnotificationclick = event => event.waitUntil((async () => {
        const { title, tag, data } = event.notification;
        await say(`worker click ${title} ${tag} ${data.number} [${event.action}]`);
        const pages = await clients.matchAll({ type: 'window' });
        if (pages.length) {
            const page = await pages[0].focus();
            await say('focused ' + page.focused);
            await pages[0].focus().catch(error => say('second ' + error.name));
        } else {
            const page = await clients.openWindow('/?opened');
            await say('opened ' + new URL(page.url).search);
        }
    })());";

#[derive(Debug)]
enum Call {
    Notify { number: u32, replaces: u32, title: String, body: String, actions: Vec<String>, has_picture: bool },
    Close(u32),
}

/// What a desktop does, without showing anything.
struct Desktop {
    last: u32,
    calls: Sender<Call>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Desktop {
    fn get_capabilities(&self) -> Vec<String> {
        ["body", "actions", "body-markup"].map(str::to_owned).to_vec()
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &mut self,
        _app: String,
        replaces: u32,
        _icon: String,
        title: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _time: i32,
    ) -> u32 {
        let number = if replaces > 0 {
            replaces
        } else {
            self.last += 1;
            self.last
        };
        let has_picture = hints.contains_key("image-data");
        let _ = self.calls.send(Call::Notify { number, replaces, title, body, actions, has_picture });
        number
    }

    fn close_notification(&self, number: u32) {
        let _ = self.calls.send(Call::Close(number));
    }
}

fn answer(mut stream: TcpStream, script: &str, said: &Sender<String>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let (kind, text): (_, Vec<u8>) = match first.split(' ').nth(1).unwrap_or_default() {
        "/say" => {
            let _ = said.send(String::from_utf8_lossy(&body).into_owned());
            ("text/plain", vec![])
        }
        "/gone" => ("text/plain", if GONE.load(Ordering::Relaxed) { b"yes".into() } else { vec![] }),
        "/worker.js" => ("text/javascript", WORKER.into()),
        "/icon.png" => {
            let mut png = std::io::Cursor::new(Vec::new());
            let image = image::RgbaImage::from_pixel(600, 300, image::Rgba([200, 30, 30, 255]));
            image.write_to(&mut png, image::ImageFormat::Png).unwrap();
            ("image/png", png.into_inner())
        }
        path if path.starts_with("/?") || path == "/" => {
            ("text/html", PAGE.replace("SCRIPT", script).into())
        }
        _ => ("text/plain", vec![]),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        text.len()
    )?;
    stream.write_all(&text)
}

struct Person {
    display: String,
    screen: Child,
    bus: Child,
    browser: Option<Child>,
    desktop: Connection,
    calls: Receiver<Call>,
    said: Receiver<String>,
    home: PathBuf,
}

impl Drop for Person {
    fn drop(&mut self) {
        for child in self.browser.iter_mut().chain([&mut self.screen, &mut self.bus]) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn first_line(child: &mut Child) -> String {
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    line.trim().to_owned()
}

impl Person {
    /// Opens the browser with a page that runs a script.
    fn new(name: &str, script: &'static str, is_allowed: bool) -> Self {
        Self::with(name, script, is_allowed, &[])
    }

    fn with(
        name: &str,
        script: &'static str,
        is_allowed: bool,
        variables: &[(&str, String)],
    ) -> Self {
        let mut screen = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "1280x800x24"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("this needs Xvfb");
        let display = format!(":{}", first_line(&mut screen));
        let mut bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("this needs dbus-daemon");
        let address = first_line(&mut bus);
        let (sender, calls) = channel();
        let desktop = connection::Builder::address(address.as_str())
            .and_then(|builder| builder.name(NAME))
            .and_then(|builder| builder.serve_at(PATH, Desktop { last: 0, calls: sender }))
            .and_then(connection::Builder::build)
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let (sender, said) = channel();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let sender = sender.clone();
                thread::spawn(move || answer(stream, script, &sender));
            }
        });

        let home = std::env::temp_dir().join(format!("sanderling-notes-{name}-{}", std::process::id()));
        std::fs::create_dir_all(home.join("sanderling")).unwrap();
        let allowed = if is_allowed { format!("\"{site}\"") } else { String::new() };
        let settings = format!("{{\"notifications_allowed_on\":[{allowed}]}}");
        std::fs::write(home.join("sanderling/settings.json"), settings).unwrap();
        let program = std::env::var("SANDERLING_PROGRAM");
        let program = program.unwrap_or_else(|_| env!("CARGO_BIN_EXE_sanderling").into());
        let browser = Command::new(program)
            .arg(format!("{site}/?first"))
            .env("DISPLAY", &display)
            .env("DBUS_SESSION_BUS_ADDRESS", address)
            .env_remove("WAYLAND_DISPLAY")
            .env("HOME", &home)
            .env("XDG_DATA_HOME", &home)
            .env("SANDERLING_USAGE", "0")
            .env("NO_PROXY", "localhost,127.0.0.1")
            .env("no_proxy", "localhost,127.0.0.1")
            .envs(variables.iter().map(|(name, value)| (name, value)))
            .spawn()
            .unwrap();
        Self { display, screen, bus, browser: Some(browser), desktop, calls, said, home }
    }

    fn hear(&self, expected: &str) {
        let text = self.said.recv_timeout(TIMEOUT);
        assert_eq!(text.as_deref(), Ok(expected));
    }

    /// In any order, as each is a request of its own.
    fn hear_all(&self, expected: &[&str]) {
        let mut heard: Vec<_> =
            expected.iter().map_while(|_| self.said.recv_timeout(TIMEOUT).ok()).collect();
        let mut expected = expected.to_vec();
        heard.sort();
        expected.sort();
        assert_eq!(heard, expected);
    }

    /// Clicks into the middle of the page, and allows what the browser asks then.
    fn allow(&self) {
        let (x, screen) = x11rb::connect(Some(&self.display)).unwrap();
        let root = x.setup().roots[screen].root;
        let fake = |kind, detail, x_place, y_place| {
            x.xtest_fake_input(kind, detail, 0, root, x_place, y_place, 0).unwrap();
            x.sync().unwrap();
        };
        let click = |x_place, y_place| {
            fake(xproto::MOTION_NOTIFY_EVENT, 0, x_place, y_place);
            thread::sleep(Duration::from_millis(300));
            fake(xproto::BUTTON_PRESS_EVENT, 1, 0, 0);
            fake(xproto::BUTTON_RELEASE_EVENT, 1, 0, 0);
        };
        click(500, 500);
        // Questions wait a moment before they take an answer.
        thread::sleep(Duration::from_millis(2500));
        // The button to allow it, in a window of the usual size.
        click(660, 298);
    }

    fn call(&self) -> Call {
        self.calls.recv_timeout(TIMEOUT).expect("the browser did not call the desktop")
    }

    fn shown(&self) -> u32 {
        match self.call() {
            Call::Notify { number, .. } => number,
            call => panic!("{call:?}"),
        }
    }

    fn click(&self, number: u32, key: &str) {
        self.signal("ActionInvoked", &(number, key));
        self.signal("NotificationClosed", &(number, 3u32));
    }

    fn signal<B>(&self, name: &str, body: &B)
    where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.desktop.emit_signal(None::<&str>, PATH, NAME, name, body).unwrap();
    }
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn a_page_shows_replaces_and_hears() {
    let person = Person::new(
        "page",
        "say('may ' + Notification.permission);
         const first = watch('first', new Notification('One <b>&', {
             body: 'Text <a>', icon: '/icon.png', tag: 'x', data: { a: [1] } }));
         say('data ' + first.data.a[0]);
         first.onshow = () => {
             const second = watch('second', new Notification('Two', { tag: 'x' }));
             second.onshow = () => {
                 const third = watch('third', new Notification('Three'));
                 third.onshow = () => third.close();
             };
         };",
        true,
    );
    person.hear_all(&["may granted", "data 1", "first show", "second show", "first close", "third show", "third close"]);
    let Call::Notify { number, replaces: 0, title, body, has_picture: true, .. } = person.call() else {
        panic!("the first one is wrong");
    };
    assert_eq!(title, "One <b>&");
    assert!(body.starts_with("http://localhost:"), "{body}");
    assert!(body.ends_with("\nText &lt;a&gt;"), "{body}");
    let Call::Notify { number: second, replaces, .. } = person.call() else {
        panic!("the second one is missing");
    };
    assert_eq!((second, replaces), (number, number));
    let third = person.shown();
    assert!(matches!(person.call(), Call::Close(number) if number == third));
    // It is only in the desktop's list now.
    person.signal("NotificationClosed", &(number, 1u32));
    person.click(number, "default");
    person.hear_all(&["second click", "second close"]);
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn nobody_shows_any_without_permission() {
    let person = Person::new(
        "refused",
        "await say('may ' + Notification.permission);
         await say('asked ' + await Notification.requestPermission());
         watch('one', new Notification('One'));
         const registration = await navigator.serviceWorker.register('/worker.js');
         await navigator.serviceWorker.ready;
         await registration.showNotification('Two').catch(error => say('worker ' + error.name));",
        false,
    );
    person.hear("may default");
    // There was no click on the page.
    person.hear("asked default");
    person.hear_all(&["one error", "worker TypeError"]);
    assert!(person.calls.try_recv().is_err());
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn the_user_is_asked_after_a_click() {
    let person = Person::new(
        "asked",
        "const registration = await navigator.serviceWorker.register('/worker.js');
         const { active } = await navigator.serviceWorker.ready;
         document.documentElement.onclick = async () => {
             await say('asked ' + await Notification.requestPermission());
             await say('may ' + Notification.permission);
             active.postMessage('may');
             watch('one', new Notification('One'));
         };
         document.documentElement.style.height = '100vh';
         active.postMessage('may');",
        false,
    );
    person.hear("worker may default");
    person.allow();
    person.hear("asked granted");
    person.hear("may granted");
    person.hear_all(&["worker may granted", "one show"]);
    person.shown();
}

const WITH_WORKER: &str = "
    if (query.has('opened')) return say('the page opened ' + document.referrer);
    const registration = await navigator.serviceWorker.register('/worker.js');
    await navigator.serviceWorker.ready;
    await registration.showNotification('Mail', { tag: 't', data: { number: 7 },
        actions: [{ action: 'yes', title: 'Yes' }, { action: 'no', title: 'No' }] });
    const all = await registration.getNotifications();
    await say('all ' + all.map(one => one.title + one.data.number + one.actions[1].title));
    await registration.showNotification('Other', { tag: 'u' });
    (await registration.getNotifications({ tag: 'u' }))[0].close();
    await say('left ' + (await registration.getNotifications()).length);
    registration.active.postMessage('open');";

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn a_worker_hears_of_clicks_and_shows_its_page() {
    let person = Person::new("worker", WITH_WORKER, true);
    person.hear("all Mail7No");
    person.hear("left 1");
    person.hear("without click InvalidAccessError");
    let Call::Notify { number, actions, .. } = person.call() else {
        panic!("it is missing");
    };
    assert_eq!(actions, ["default", "Open", "0", "Yes", "1", "No"]);
    let other = person.shown();
    assert!(matches!(person.call(), Call::Close(number) if number == other));
    person.click(number, "1");
    person.hear("worker click Mail t 7 [no]");
    person.hear("focused true");
    person.hear("second InvalidAccessError");
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn a_worker_opens_a_page_when_all_are_closed() {
    // The page goes elsewhere, so that the site has none.
    let person = Person::new(
        "alone",
        "if (query.has('opened')) return say('the page opened');
         const registration = await navigator.serviceWorker.register('/worker.js');
         await navigator.serviceWorker.ready;
         await registration.showNotification('Gone', { tag: 'g', data: { number: 1 } });
         await registration.showNotification('Mail', { tag: 't', data: { number: 7 } });
         await say('ready');
         location.replace('http://127.0.0.1:' + location.port + '/elsewhere');",
        true,
    );
    person.hear("ready");
    let (gone, number) = (person.shown(), person.shown());
    // The worker has to end too.
    thread::sleep(Duration::from_secs(8));
    person.signal("NotificationClosed", &(gone, 2u32));
    person.hear("closed g");
    let start = Instant::now();
    person.click(number, "default");
    person.hear("worker click Mail t 7 []");
    person.hear_all(&["the page opened", "opened ?opened"]);
    println!("The page was there after {:?}", start.elapsed());
}

/// Ends a connection as if the network had gone.
const BREAK: &str = "break";

/// What our service for push messages does, for one browser.
struct Relay {
    address: String,
    /// What the browser says, and its login at each connection.
    heard: Receiver<String>,
    texts: Sender<String>,
}

impl Relay {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("ws://{}/browser", listener.local_addr().unwrap());
        let (say, heard) = channel();
        let (texts, to_send) = channel::<String>();
        let mut known: Vec<String> = Vec::new();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut login = String::new();
                let note = |request: &Request, response: Response| {
                    let header = request.headers().get("Authorization");
                    login = header.map_or("", |value| value.to_str().unwrap()).to_owned();
                    assert!(request.headers().get("Cookie").is_none());
                    Ok(response)
                };
                let mut socket = tungstenite::accept_hdr(stream, note).unwrap();
                let _ = say.send(format!("login {login}"));
                socket.send(Message::text(json!({ "known": known }).to_string())).unwrap();
                socket.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
                'open: loop {
                    for text in to_send.try_iter() {
                        if text == BREAK {
                            break 'open;
                        }
                        socket.send(Message::text(text)).unwrap();
                    }
                    match socket.read() {
                        Ok(Message::Text(text)) => {
                            let message: Value = serde_json::from_str(&text).unwrap();
                            if let Some(id) = message["subscribe"]["id"].as_str() {
                                known.push(id.to_owned());
                            }
                            if let Some(id) = message["unsubscribe"]["id"].as_str() {
                                known.retain(|other| other != id);
                            }
                            let _ = say.send(text.to_string());
                        }
                        Ok(_) => {}
                        Err(tungstenite::Error::Io(error))
                            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                        Err(_) => break,
                    }
                }
                let _ = say.send("closed".into());
            }
        });
        Self { address, heard, texts }
    }

    fn hear(&self) -> String {
        let text = self.heard.recv_timeout(TIMEOUT).expect("the browser says nothing to the relay");
        println!("The relay hears {text}");
        text
    }

    fn hear_json(&self) -> Value {
        let text = self.hear();
        serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"))
    }

    fn say(&self, message: Value) {
        self.texts.send(message.to_string()).unwrap();
    }
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn a_server_reaches_its_worker() {
    let key = base64url(&sanderling_push::Keys::new().unwrap().public());
    let script = format!(
        "const registration = await navigator.serviceWorker.register('/worker.js');
         await navigator.serviceWorker.ready;
         const manager = registration.pushManager;
         const old = await manager.getSubscription();
         if (query.has('first')) {{
             const fails = options => manager.subscribe(options).catch(error => error.name);
             await say(`old ${{old}} ${{await manager.permissionState({{ userVisibleOnly: true }})}} `
                 + await fails() + ' ' + await fails({{ userVisibleOnly: true }}) + ' '
                 + await fails({{ userVisibleOnly: true, applicationServerKey: 'abc' }}));
             const key = '{key}';
             const options = {{ userVisibleOnly: true, applicationServerKey: key }};
             const own = await manager.subscribe(options);
             await say(JSON.stringify(own));
             const same = await manager.subscribe(options);
             await say(`same ${{same.endpoint === own.endpoint}} `
                 + `${{same.options.applicationServerKey.byteLength}} ${{same.getKey('auth').byteLength}}`);
             location.replace('http://127.0.0.1:' + location.port + '/elsewhere');
         }} else {{
             await say('old ' + old.endpoint);
             await say('ended ' + await old.unsubscribe() + ' ' + await old.unsubscribe());
         }}"
    );
    let relay = Relay::new();
    let variables = [("SANDERLING_PUSH_RELAY", relay.address.clone())];
    let person = Person::with("push", script.leak(), true, &variables);
    person.hear("old null granted NotAllowedError NotSupportedError InvalidAccessError");

    assert!(relay.hear().starts_with("login Basic "));
    let wish = relay.hear_json();
    assert_eq!(wish["subscribe"]["key"], key);
    let id = wish["subscribe"]["id"].as_str().unwrap();
    let address = "https://push.example/m/abc";
    relay.say(json!({ "subscribed": { "id": id, "address": address } }));
    let own: Value = serde_json::from_str(&person.said.recv_timeout(TIMEOUT).unwrap()).unwrap();
    assert_eq!((&own["endpoint"], &own["expirationTime"]), (&json!(address), &Value::Null));
    person.hear("same true 65 16");

    let part = |name: &str| from_base64url(own["keys"][name].as_str().unwrap()).unwrap();
    let send = |number: i64, text: &str| {
        let body = sanderling_push::encrypt(text.as_bytes(), &part("p256dh"), &part("auth"));
        let body = base64url(&body.unwrap());
        relay.say(json!({ "message": { "number": number, "id": id, "body": body } }));
    };
    // By now, the browser shows another site.
    thread::sleep(Duration::from_secs(2));
    send(1, r#"{"title":"News"}"#);
    assert_eq!(relay.hear_json(), json!({ "done": 1 }));
    person.hear(r#"push {"title":"News"}"#);
    let Call::Notify { title, .. } = person.call() else { panic!("it is missing") };
    assert_eq!(title, "News");

    // The same one again, and one that somebody has changed, do nothing.
    send(1, "again");
    assert_eq!(relay.hear_json(), json!({ "done": 1 }));
    relay.say(json!({ "message": { "number": 2, "id": id, "body": base64url(&[1; 200]) } }));
    assert_eq!(relay.hear_json(), json!({ "done": 2 }));

    // The user sees it if the site says nothing.
    relay.say(json!({ "message": { "number": 3, "id": id, "body": "" } }));
    assert_eq!(relay.hear_json(), json!({ "done": 3 }));
    person.hear("push without text");
    let Call::Notify { number, title, body, .. } = person.call() else { panic!("it is missing") };
    assert!(title.starts_with("http://localhost:"), "{title}");
    assert!(body.contains("updated in the background"), "{body}");
    person.click(number, "default");
    person.hear(&format!("old {address}"));
    person.hear("ended true false");
    assert_eq!(relay.hear_json(), json!({ "unsubscribe": { "id": id } }));
    // Without a subscription there is no connection.
    assert_eq!(relay.hear(), "closed");
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn a_subscription_lives_as_long_as_its_worker() {
    let key = base64url(&sanderling_push::Keys::new().unwrap().public());
    let script = format!(
        "const registration = await navigator.serviceWorker.register('/worker.js');
         await navigator.serviceWorker.ready;
         const state = await navigator.permissions.query({{ name: 'push', userVisibleOnly: true }});
         await say('push ' + state.state);
         const options = {{ userVisibleOnly: true, applicationServerKey: '{key}' }};
         const two = [1, 2].map(() => registration.pushManager.subscribe(options));
         const [first, second] = await Promise.allSettled(two);
         await say(first.status + ' ' + second.status);
         while (!(await (await fetch('/gone')).text())) await new Promise(done => setTimeout(done, 200));
         await registration.unregister();
         await say('unregistered');"
    );
    let relay = Relay::new();
    let variables = [("SANDERLING_PUSH_RELAY", relay.address.clone())];
    let person = Person::with("lives", script.leak(), true, &variables);
    person.hear("push granted");
    let login = relay.hear();
    let ids = [0, 1].map(|_| relay.hear_json()["subscribe"]["id"].as_str().unwrap().to_owned());
    for id in &ids {
        let address = "https://push.example/m/abc";
        relay.say(json!({ "subscribed": { "id": id, "address": address } }));
    }
    person.hear("fulfilled fulfilled");
    // There is only one for a worker.
    assert_eq!(relay.hear_json(), json!({ "unsubscribe": { "id": ids[1] } }));

    // The network goes and comes back, and the relay knows the browser.
    relay.texts.send(BREAK.into()).unwrap();
    assert_eq!(relay.hear(), "closed");
    assert_eq!(relay.hear(), login);
    relay.say(json!({ "message": { "number": 1, "id": ids[0], "body": "" } }));
    assert_eq!(relay.hear_json(), json!({ "done": 1 }));
    person.hear("push without text");

    GONE.store(true, Ordering::Relaxed);
    person.hear("unregistered");
    assert_eq!(relay.hear_json(), json!({ "unsubscribe": { "id": ids[0] } }));
    assert_eq!(relay.hear(), "closed");
    // The user saw the page all the time.
    assert!(person.calls.try_recv().is_err());
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn without_a_relay_there_is_no_push() {
    let person = Person::with(
        "no_push",
        "const registration = await navigator.serviceWorker.register('/worker.js');
         await say(`push ${'PushManager' in window} ${'pushManager' in registration}`);",
        true,
        &[("SANDERLING_PUSH_RELAY", String::new())],
    );
    person.hear("push false false");
}
