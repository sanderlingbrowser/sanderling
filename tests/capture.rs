//! What a page has to ask the user for, in the real program, on a screen that nobody sees: cameras,
//! microphones, screens, and where the user is. The devices and the place are made up. It needs Xvfb and the system's libraries for drawing, and is left out without them:
//! `cargo test --release --test capture -- --ignored --test-threads 1`.
//!
//! `SANDERLING_PICTURES` is a folder for pictures of what the user sees, and `SANDERLING_PROGRAM` a
//! browser to test in place of the one that was built with this.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConfigureWindowAux, ConnectionExt as _, ImageFormat, InputFocus};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const TIMEOUT: Duration = Duration::from_secs(20);
/// Longer than questions wait before they take an answer.
const CALM: Duration = Duration::from_millis(1000);
const SCALE: i32 = 2;
const SIZE: (u16, u16) = (2560, 1600);

const ENTER: u8 = 36;
const ESCAPE: u8 = 9;
const TAB: u8 = 23;
const RIGHT: u8 = 114;

/// `say` tells the test something. `ask` wants devices.
const SCRIPT: &str = "
    const say = text => fetch('/say', { method: 'POST', body: text });
    const list = async () => {
        const all = await navigator.mediaDevices.enumerateDevices();
        return all.map(one => one.kind + ':' + one.label + ':' + one.deviceId.length).join(',');
    };
    const use = (name, stream) => {
        window.stream = stream;
        const tracks = stream.getTracks();
        for (const track of tracks) track.onended = () => say(name + ' ended ' + track.kind);
        say(name + ' got ' + tracks.map(track => track.kind).sort().join('+'));
        const video = document.querySelector('video');
        video.srcObject = stream;
        for (const track of stream.getVideoTracks()) {
            const { width, height } = track.getSettings();
            say(name + ' is ' + width + 'x' + height);
        }
        video.onresize = () => video.videoWidth
            && say(name + ' shows ' + video.videoWidth + 'x' + video.videoHeight);
        video.play();
    };
    const ask = (name, wish) => navigator.mediaDevices.getUserMedia(wish).then(
        stream => use(name, stream), error => say(name + ' ' + error.name));
    const share = name => navigator.mediaDevices.getDisplayMedia({ video: true }).then(
        stream => use(name, stream), error => say(name + ' ' + error.name));";

const STYLE: &str = "body { font: 18px sans-serif; margin: 40px; color: #223; background: #f4f6fa }
    video { width: 640px; border-radius: 12px; background: #cdd5e2 }";

/// The scripts of the pages, by their number, which is their address.
type Scripts = Arc<Mutex<Vec<String>>>;

fn answer(mut stream: TcpStream, scripts: &Scripts, said: &Sender<String>) -> std::io::Result<()> {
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
    let page = match first.split(' ').nth(1).unwrap_or_default() {
        "/say" => {
            let _ = said.send(String::from_utf8_lossy(&body).into_owned());
            String::new()
        }
        "/favicon.ico" => String::new(),
        path => {
            let number = path.trim_start_matches("/meeting-").parse::<usize>().ok();
            let script = number.and_then(|number| scripts.lock().unwrap().get(number).cloned());
            format!(
                "<!DOCTYPE html><title>Meeting</title><style>{STYLE}</style><h1>Weekly meeting</h1>\
                 <video muted></video><script>{SCRIPT}{}</script>",
                script.unwrap_or_default()
            )
        }
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

/// The screen, the browser on it, and the site.
struct Person {
    screen: Child,
    browser: Option<Child>,
    /// Where the user is, or "denied" if the system does not tell. None is a system without any
    /// service for it.
    position: Option<&'static str>,
    x: RustConnection,
    root: xproto::Window,
    display: String,
    home: PathBuf,
    port: u16,
    scripts: Scripts,
    said: Receiver<String>,
    unheard: RefCell<Vec<String>>,
}

impl Drop for Person {
    fn drop(&mut self) {
        self.close();
        let _ = self.screen.kill();
        let _ = self.screen.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Person {
    fn new(name: &str, appearance: &str) -> Self {
        let mut screen = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", &format!("{}x{}x24", SIZE.0, SIZE.1)])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("this needs Xvfb");
        let mut number = String::new();
        let output = screen.stdout.take().unwrap();
        BufReader::new(output).read_line(&mut number).unwrap();
        let display = format!(":{}", number.trim());
        let (x, _) = x11rb::connect(Some(&display)).unwrap();
        let root = x.setup().roots[0].root;

        let home = std::env::temp_dir().join(format!("sanderling-capture-{name}-{}", std::process::id()));
        let folder = home.join("sanderling");
        std::fs::create_dir_all(&folder).unwrap();
        let settings = format!("{{\"appearance\":\"{appearance}\"}}");
        std::fs::write(folder.join("settings.json"), settings).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, said) = channel();
        let scripts = Scripts::default();
        let of_server = scripts.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (scripts, sender) = (of_server.clone(), sender.clone());
                thread::spawn(move || answer(stream, &scripts, &sender));
            }
        });
        Self { screen, browser: None, position: Some("52.5,13.4"), x, root, display, home, port, scripts, said, unheard: RefCell::default() }
    }

    fn address(&self, script: &str) -> String {
        let mut scripts = self.scripts.lock().unwrap();
        scripts.push(script.into());
        format!("http://localhost:{}/meeting-{}", self.port, scripts.len() - 1)
    }

    /// Starts the browser with a page that runs a script.
    fn open(&mut self, script: &str) {
        self.open_address(&self.address(script));
    }

    fn open_address(&mut self, address: &str) {
        let program = std::env::var("SANDERLING_PROGRAM");
        let program = program.unwrap_or_else(|_| env!("CARGO_BIN_EXE_sanderling").into());
        let mut command = Command::new(program);
        command
            .arg(address)
            .env("DISPLAY", &self.display)
            .env_remove("WAYLAND_DISPLAY")
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", &self.home)
            .env("SANDERLING_USAGE", "0")
            // Calls do not go around a proxy, which the machine may have.
            .env("NO_PROXY", "localhost,127.0.0.1,192.0.2.1")
            .env("no_proxy", "localhost,127.0.0.1,192.0.2.1")
            .env("SANDERLING_PRETEND_DEVICES", "1")
            .env_remove("SANDERLING_ALLOW_CAPTURE")
            .env("WINIT_X11_SCALE_FACTOR", SCALE.to_string());
        match self.position {
            Some(position) => command.env("SANDERLING_PRETEND_POSITION", position),
            // There is no bus there, so nobody is asked where this computer really is.
            None => (command.env_remove("SANDERLING_PRETEND_POSITION"))
                .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nowhere"),
        };
        self.browser = Some(command.spawn().unwrap());
        let start = Instant::now();
        // There is no window manager to give the window its place and the keyboard.
        let window = loop {
            assert!(start.elapsed() < TIMEOUT, "there is no window");
            let children = self.x.query_tree(self.root).unwrap().reply().unwrap().children;
            let is_ours = |window: &u32| {
                let attributes = self.x.get_window_attributes(*window).unwrap().reply();
                let size = self.x.get_geometry(*window).unwrap().reply();
                attributes.is_ok_and(|it| it.map_state == xproto::MapState::VIEWABLE)
                    && size.is_ok_and(|size| size.width > 400)
            };
            if let Some(window) = children.into_iter().find(is_ours) {
                break window;
            }
            thread::sleep(Duration::from_millis(50));
        };
        let place = ConfigureWindowAux::new().x(0).y(0).width(u32::from(SIZE.0)).height(u32::from(SIZE.1));
        self.x.configure_window(window, &place).unwrap();
        self.x.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).unwrap();
        self.x.sync().unwrap();
    }

    fn close(&mut self) {
        if let Some(mut browser) = self.browser.take() {
            let _ = browser.kill();
            let _ = browser.wait();
        }
    }

    fn fake(&self, kind: u8, detail: u8, (x, y): (i16, i16)) {
        self.x.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).unwrap();
        self.x.sync().unwrap();
    }

    fn press(&self, key: u8) {
        self.fake(xproto::KEY_PRESS_EVENT, key, (0, 0));
        self.fake(xproto::KEY_RELEASE_EVENT, key, (0, 0));
        thread::sleep(CALM);
    }

    /// So quickly that it can have been meant for something else.
    fn press_twice(&self, key: u8) {
        for _ in 0..2 {
            self.fake(xproto::KEY_PRESS_EVENT, key, (0, 0));
            self.fake(xproto::KEY_RELEASE_EVENT, key, (0, 0));
        }
        thread::sleep(CALM);
    }

    /// At a place in pixels of a screen without scaling. A negative one is from the right.
    fn click(&self, x: i32, y: i32) {
        let x = x * SCALE + if x < 0 { i32::from(SIZE.0) } else { 0 };
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, (x as i16, (y * SCALE) as i16));
        thread::sleep(Duration::from_millis(100));
        self.fake(xproto::BUTTON_PRESS_EVENT, 1, (0, 0));
        self.fake(xproto::BUTTON_RELEASE_EVENT, 1, (0, 0));
        thread::sleep(CALM);
    }

    /// Waits until the page says this. What else it says is for later: every word is a request of
    /// its own, and they can come in any order.
    fn hear(&self, expected: &str) {
        let mut others = self.unheard.borrow_mut();
        if let Some(index) = others.iter().position(|text| text == expected) {
            others.remove(index);
            return;
        }
        let start = Instant::now();
        while let Some(left) = TIMEOUT.checked_sub(start.elapsed()) {
            match self.said.recv_timeout(left) {
                Ok(text) if text == expected => return,
                Ok(text) => others.push(text),
                Err(_) => break,
            }
        }
        self.keep("failed");
        panic!("the page did not say {expected:?}, but {others:?}");
    }

    fn hears_nothing(&self) {
        if let Ok(text) = self.said.recv_timeout(CALM) {
            self.keep("failed");
            panic!("the page said {text:?}");
        }
    }

    fn picture(&self) -> image::RgbImage {
        let (width, height) = SIZE;
        let image = self.x.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, width, height, !0);
        let data = image.unwrap().reply().unwrap().data;
        let pixels = data.as_chunks::<4>().0.iter().flat_map(|[b, g, r, _]| [*r, *g, *b]).collect();
        image::RgbImage::from_raw(width.into(), height.into(), pixels).unwrap()
    }

    fn keep(&self, name: &str) {
        if let Some(folder) = std::env::var_os("SANDERLING_PICTURES") {
            self.picture().save(Path::new(&folder).join(format!("{name}.png"))).unwrap();
        }
    }

    /// Waits until the red bar is there or not. It is below the tabs, the address and the
    /// bookmarks.
    fn sign_is(&self, expected: bool) {
        let start = Instant::now();
        loop {
            let [r, g, b] = self.picture().get_pixel(1200, SIGN as u32 * 2).0;
            let is_there = r > 60 && i32::from(r) > i32::from(g) + 20 && i32::from(r) > i32::from(b) + 20;
            if is_there == expected {
                return;
            }
            if start.elapsed() > TIMEOUT {
                self.keep("failed");
                panic!("the sign should be there: {expected}");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Waits until something of the browser is in the middle of the page.
    fn sees_question(&self) {
        let start = Instant::now();
        loop {
            // The page has nothing but its background there.
            let picture = self.picture();
            let mut dialog = (700..1000).map(|y| *picture.get_pixel(1500, y));
            if dialog.any(|pixel| pixel != *picture.get_pixel(2500, 1500)) {
                return thread::sleep(CALM);
            }
            if start.elapsed() > TIMEOUT {
                self.keep("failed");
                panic!("there is no question");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn settings(&self) -> String {
        std::fs::read_to_string(self.home.join("sanderling/settings.json")).unwrap()
    }
}

#[test]
#[ignore = "needs Xvfb"]
fn the_sign_stays_when_the_page_fills_the_screen() {
    let mut person = Person::new("fills", "light");
    // The tabs are at the side.
    let settings = person.home.join("sanderling/settings.json");
    std::fs::write(settings, r#"{"appearance":"light","vertical_tabs":true}"#).unwrap();
    person.open(&format!(
        "ask('call', {BOTH}); document.onkeydown = event => event.key === 'n'
            && document.documentElement.requestFullscreen().then(() => say('full'));"
    ));
    person.sees_question();
    person.press(ENTER);
    person.press(ENTER);
    person.hear("call got audio+video");
    thread::sleep(CALM);
    person.keep("side");
    person.press(N);
    person.hear("full");
    thread::sleep(CALM);
    person.keep("full-screen");
    // The left end of the small sign, next to its dot.
    let left = SIZE.0 as u32 - 2 * (14 + 82);
    let [r, g, b] = person.picture().get_pixel(left + 12, 2 * (14 + 15)).0;
    assert!(r > g + 30 && r > b + 30, "{r} {g} {b}");
}

/// The middle of the sign.
const SIGN: i32 = 80 + 30 + 17;

const BOTH: &str = "{ audio: true, video: true }";

fn call(appearance: &str) {
    let mut person = Person::new(appearance, appearance);
    let next = person.address("say('next')");
    person.open(&format!(
        "list().then(all => say('before ' + all)).then(() => ask('call', {BOTH}))
            .then(list).then(all => say('after ' + all));
        document.onkeydown = event => event.key === 'n' && (location.href = '{next}');"
    ));
    // One of each kind without a name, and no speaker.
    person.hear("before audioinput::0,videoinput::0");
    person.sees_question();
    person.sign_is(false);
    person.keep(&format!("question-{appearance}"));
    // The first shows what the second does.
    person.press(ENTER);
    person.hears_nothing();
    person.press(ENTER);
    person.hear("call got audio+video");
    person.hear(
        "after audioinput:Pretend microphone:64,videoinput:Pretend camera:64,\
         audiooutput:Pretend speaker:64",
    );
    person.sign_is(true);
    thread::sleep(CALM);
    person.keep(&format!("sign-{appearance}"));

    person.press(N);
    person.hear("next");
    person.sign_is(false);
}

const N: u8 = 57;

#[test]
#[ignore = "needs Xvfb"]
fn a_call_in_a_light_window() {
    call("light");
}

#[test]
#[ignore = "needs Xvfb"]
fn a_call_in_a_dark_window() {
    call("dark");
}

#[test]
#[ignore = "needs Xvfb"]
fn pictures_come_and_stop_ends_them() {
    let mut person = Person::new("stop", "light");
    person.open("ask('call', { video: { width: { exact: 640 }, height: { exact: 480 } } })");
    person.sees_question();
    person.press_twice(ENTER);
    person.hears_nothing();
    person.press(ENTER);
    person.hear("call got video");
    person.hear("call is 640x480");
    person.hear("call shows 640x480");
    person.sign_is(true);
    person.click(-35, SIGN);
    person.hear("call ended video");
    person.sign_is(false);
}

#[test]
#[ignore = "needs Xvfb"]
fn refusing_lasts_until_the_page_loads_again() {
    let mut person = Person::new("refuse", "light");
    person.open(&format!(
        "ask('one', {BOTH}).then(() => ask('two', {BOTH})); \
         document.onkeydown = event => event.key === 'n' && location.reload();"
    ));
    person.sees_question();
    person.press(ESCAPE);
    person.hear("one NotAllowedError");
    person.hear("two NotAllowedError");
    person.press(N);
    person.sees_question();
    person.hears_nothing();
}

#[test]
#[ignore = "needs Xvfb"]
fn always_is_kept() {
    let mut person = Person::new("always", "light");
    let script = format!("ask('call', {BOTH})");
    person.open(&script);
    person.sees_question();
    person.press(TAB);
    person.press(TAB);
    person.press(ENTER);
    person.hear("call got audio+video");
    let settings = person.settings();
    let site = format!("http://localhost:{}", person.port);
    assert_eq!(settings.matches(&site).count(), 2, "{settings}");
    person.close();
    person.open(&script);
    person.hear("call got audio+video");
}

fn screens(appearance: &str) {
    let mut person = Person::new(&format!("screens-{appearance}"), appearance);
    person.open("document.onkeydown = event => event.key === 'n' && share('screen'); say('ready')");
    person.hear("ready");
    // The page has to be the one that gets the keys.
    person.click(900, 700);
    person.press(N);
    person.sees_question();
    person.press(ESCAPE);
    person.hear("screen NotAllowedError");
    person.press(N);
    person.sees_question();
    // Nothing is chosen yet.
    person.press(ENTER);
    person.hears_nothing();
    person.press(RIGHT);
    person.press(RIGHT);
    person.keep(&format!("screens-{appearance}"));
    person.press(ENTER);
    person.hear("screen got video");
    person.hear("screen is 640x480");
    person.hear("screen shows 640x480");
    person.sign_is(true);
    thread::sleep(CALM);
    person.keep(&format!("screen-sign-{appearance}"));
}

#[test]
#[ignore = "needs Xvfb"]
fn choosing_a_screen_in_a_light_window() {
    screens("light");
}

#[test]
#[ignore = "needs Xvfb"]
fn choosing_a_screen_in_a_dark_window() {
    screens("dark");
}

/// Tabs that nobody looks at sleep, which would end a call. This one has no sound and no picture.
#[test]
#[ignore = "needs Xvfb"]
fn a_tab_in_a_call_does_not_sleep() {
    const CALLS: &str = "
        const [a, b] = [new RTCPeerConnection(), new RTCPeerConnection()];
        a.onicecandidate = event => event.candidate && b.addIceCandidate(event.candidate);
        b.onicecandidate = event => event.candidate && a.addIceCandidate(event.candidate);
        window.connections = [a, b];
        const channel = a.createDataChannel('words');
        const begin = () => { say('ready'); setInterval(() => say('awake'), 500); };";
    const ANSWERED: &str = "
        channel.onopen = begin;
        (async () => {
            await a.setLocalDescription();
            await b.setRemoteDescription(a.localDescription);
            await b.setLocalDescription();
            await a.setRemoteDescription(b.localDescription);
        })();";
    const NOBODY: &str = "a.setLocalDescription().then(begin);";

    for (is_answered, script) in [(false, NOBODY), (true, ANSWERED)] {
        let mut person = Person::new("sleep", "light");
        // Three seconds.
        let settings = person.home.join("sanderling/settings.json");
        std::fs::write(settings, "{\"sleep_after_minutes\":0.05}").unwrap();
        person.open(&format!("{CALLS}{script}"));
        person.hear("ready");
        // Control and T: a new tab in front of it.
        person.fake(xproto::KEY_PRESS_EVENT, 37, (0, 0));
        person.press(28);
        person.fake(xproto::KEY_RELEASE_EVENT, 37, (0, 0));
        thread::sleep(Duration::from_secs(9));
        while person.said.try_recv().is_ok() {}
        let still = person.said.recv_timeout(Duration::from_secs(4));
        assert_eq!(still.is_ok(), is_answered, "{still:?}");
    }
}

/// `place` asks where the user is, and `state` what the page knows about that.
const PLACES: &str = "
    const where = ({ coords }) => coords.latitude.toFixed(1) + ',' + coords.longitude.toFixed(1);
    const place = name => new Promise(done => navigator.geolocation.getCurrentPosition(
        position => done(say(name + ' ' + where(position))),
        error => done(say(name + ' error ' + error.code))));
    const state = async (name, what = 'geolocation') =>
        say(name + ' ' + (await navigator.permissions.query({ name: what })).state);
    const onKey = (key, act) => addEventListener('keydown', event => event.key === key && act());";

const B: u8 = 56;

#[test]
#[ignore = "needs Xvfb"]
fn a_place_is_told_until_the_page_goes() {
    let mut person = Person::new("place", "light");
    person.open(&format!(
        "{PLACES} state('first').then(() => place('one')).then(() => state('then'))
            .then(() => place('two'));
        onKey('n', () => location.reload());"
    ));
    person.hear("first prompt");
    person.sees_question();
    person.keep("place-question");
    // The first shows what the second does.
    person.press(ENTER);
    person.hears_nothing();
    person.press(ENTER);
    person.hear("one 52.5,13.4");
    person.hear("then granted");
    person.hear("two 52.5,13.4");
    person.press(N);
    person.hear("first prompt");
    person.sees_question();
    person.press(ESCAPE);
    person.hear("one error 1");
    person.hear("then denied");
    person.hear("two error 1");
    assert!(!person.settings().contains("localhost"));
}

/// A frame of another site may only ask if the page lets it, and then the question names both.
#[test]
#[ignore = "needs Xvfb"]
fn frames_need_the_page_to_let_them() {
    let mut person = Person::new("frames", "light");
    let frame = |person: &Person, name: &str| {
        let address = person.address(&format!("{PLACES} state('{name}').then(() => place('{name}'))"));
        address.replace("localhost", "127.0.0.1")
    };
    let (closed, open) = (frame(&person, "closed"), frame(&person, "open"));
    person.open(&format!(
        "const add = (src, allow) => document.body.append(Object.assign(
            document.createElement('iframe'), {{ src, allow, style: 'position: fixed; top: 9999px' }}));
        onload = () => {{ add('{closed}', ''); onkeydown = event => event.key === 'n' && add('{open}', 'geolocation'); }}"
    ));
    person.hear("closed error 1");
    person.click(900, 700);
    person.press(N);
    person.sees_question();
    person.keep("frame-question");
    person.press(ENTER);
    person.press(ENTER);
    person.hear("open 52.5,13.4");
}

#[test]
#[ignore = "needs Xvfb"]
fn the_system_can_say_no() {
    no_location("denied", Some("denied"), 1);
}

#[test]
#[ignore = "needs Xvfb"]
fn the_system_can_have_no_service() {
    no_location("missing", None, 2);
}

/// The page gets an error, and the user reads why.
fn no_location(name: &str, position: Option<&'static str>, code: u8) {
    let mut person = Person::new(name, "light");
    person.position = position;
    person.open(&format!("{PLACES} place('one').then(() => place('two'))"));
    person.sees_question();
    person.press(ENTER);
    person.press(ENTER);
    person.hear(&format!("one error {code}"));
    person.hear(&format!("two error {code}"));
    person.sees_question();
    person.keep(&format!("no-location-{name}"));
}

/// The button is at the left end of the address bar.
const SITE: (i32, i32) = (8 + 4 + 3 * 32 + 5 + 12, 60);

#[test]
#[ignore = "needs Xvfb"]
fn the_button_for_the_site_takes_it_back() {
    let mut person = Person::new("take-back", "light");
    person.open(&format!(
        "{PLACES} let last = ''; let count = 0;
        navigator.geolocation.watchPosition(
            ({{ coords }}) => coords.latitude !== last && (last = coords.latitude, ++count === 3) && say('moved'),
            error => say('watch error ' + error.code));
        onKey('b', () => state('now').then(() => place('again')));"
    ));
    person.sees_question();
    person.press(TAB);
    person.press(TAB);
    person.press(ENTER);
    person.hear("moved");
    let site = format!("http://localhost:{}", person.port);
    assert!(person.settings().contains("\"location_allowed_on\""), "{}", person.settings());
    assert!(person.settings().contains(&site));
    person.click(SITE.0, SITE.1);
    person.keep("site-menu");
    // The name and the connection cannot be chosen: camera, microphone, location.
    for _ in 0..3 {
        person.press(DOWN);
    }
    person.press(RIGHT);
    person.keep("site-menu-location");
    // Ask, Allow, Block.
    person.press(END);
    person.press(ENTER);
    person.hear("watch error 1");
    assert!(person.settings().contains("\"location_blocked_on\""), "{}", person.settings());
    person.click(900, 700);
    person.press(B);
    person.hear("now denied");
    person.hear("again error 1");
}

const DOWN: u8 = 116;
const END: u8 = 115;

#[test]
#[ignore = "needs Xvfb"]
fn what_is_allowed_shows_in_the_settings() {
    let mut person = Person::new("settings", "light");
    let settings = person.home.join("sanderling/settings.json");
    std::fs::write(
        settings,
        r#"{"appearance":"light","location_allowed_on":["maps.example"],
            "camera_allowed_on":["meet.example"],"notifications_blocked_on":["meet.example"]}"#,
    )
    .unwrap();
    person.open_address("sanderling://settings/sites");
    // The list with both sites, where the page has its words.
    let start = Instant::now();
    loop {
        let picture = person.picture();
        let dark = (600..1700).flat_map(|x| (300..900).map(move |y| (x, y)));
        let dark = dark.filter(|(x, y)| picture.get_pixel(*x, *y).0[0] < 100).count();
        // Before the window is there, all is black.
        if (2000..100_000).contains(&dark) {
            break;
        }
        if start.elapsed() > TIMEOUT {
            person.keep("failed");
            panic!("the settings are empty");
        }
        thread::sleep(Duration::from_millis(200));
    }
    thread::sleep(CALM);
    person.keep("site-settings");
}
