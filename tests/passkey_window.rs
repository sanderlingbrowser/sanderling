//! The browser's own window for passkeys in the real program, on a screen that nobody sees. It needs
//! Xvfb and the system's libraries for drawing, and is left out without them:
//! `cargo test --release --test passkey_window -- --ignored --test-threads 1`.
//!
//! What is kept on this computer needs a keyring that is open, so that test wants
//! `SANDERLING_HAS_KEYRING=1` too, and the one with a code `SANDERLING_HAS_BLUETOOTH=1`. The devices themselves are tested in `authenticator/`.
//!
//! `SANDERLING_PICTURES` is a folder for pictures of what the user sees, and `SANDERLING_PROGRAM` a
//! browser to test in place of the one that was built with this.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    self, ConfigureWindowAux, ConnectionExt as _, ImageFormat, InputFocus,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const TIMEOUT: Duration = Duration::from_secs(30);
/// Longer than questions wait before they take an answer.
const CALM: Duration = Duration::from_millis(1000);
const SIZE: (u16, u16) = (1600, 1200);

const ENTER: u8 = 36;
const ESCAPE: u8 = 9;
const DOWN: u8 = 116;
const UP: u8 = 111;
/// The digits 1 to 4.
const PIN: [u8; 4] = [10, 11, 12, 13];

/// A click makes a passkey, and the next ones use it.
const PAGE: &str = "<!DOCTYPE html><title>Shop</title>
    <body style='background: #eef; font: 18px sans-serif; margin: 40px'><h1>Shop</h1><script>
    const say = text => fetch('/say', { method: 'POST', body: text });
    const bytes = (...numbers) => new Uint8Array(numbers);
    const challenge = bytes(1, 2, 3);
    let made = null;
    const make = () => navigator.credentials.create({ publicKey: {
        rp: { name: 'Shop' }, user: { id: bytes(9), name: 'ann@example.com', displayName: 'Ann' },
        challenge, pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
        authenticatorSelection: { residentKey: 'required' } } });
    const check = async used => {
        const key = await crypto.subtle.importKey('spki', made.response.getPublicKey(),
            { name: 'ECDSA', namedCurve: 'P-256' }, false, ['verify']);
        const hash = await crypto.subtle.digest('SHA-256', used.response.clientDataJSON);
        const data = new Uint8Array([...new Uint8Array(used.response.authenticatorData), ...new Uint8Array(hash)]);
        // From ASN.1 to the plain form.
        const from = new Uint8Array(used.response.signature);
        const part = at => [...Array(32).fill(0), ...from.slice(at + 2, at + 2 + from[at + 1])].slice(-32);
        const signature = new Uint8Array([...part(2), ...part(4 + from[3])]);
        return crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, key, signature, data);
    };
    onclick = async () => {
        try {
            if (!made) { made = await make(); say('made ' + made.authenticatorAttachment); }
            else { say('right ' + await check(await navigator.credentials.get({ publicKey: { challenge } }))); }
        } catch (error) { say(error.name); }
    };
    PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable().then(is => say('own ' + is));
    </script>";

fn answer(mut stream: TcpStream, said: &Sender<String>) -> std::io::Result<()> {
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
    let page = match first.split(' ').nth(1).unwrap_or_default() {
        "/say" => {
            let mut text = vec![0; length];
            reader.read_exact(&mut text)?;
            let _ = said.send(String::from_utf8_lossy(&text).into_owned());
            ""
        }
        "/" => PAGE,
        _ => "",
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
    browser: Child,
    x: RustConnection,
    root: xproto::Window,
    home: PathBuf,
    said: Receiver<String>,
}

impl Drop for Person {
    fn drop(&mut self) {
        let _ = self.browser.kill();
        let _ = self.browser.wait();
        let _ = self.screen.kill();
        let _ = self.screen.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Person {
    fn new(name: &str, appearance: &str) -> Self {
        let mut screen = Command::new("Xvfb")
            .args([
                "-displayfd",
                "1",
                "-screen",
                "0",
                &format!("{}x{}x24", SIZE.0, SIZE.1),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("this needs Xvfb");
        let mut number = String::new();
        BufReader::new(screen.stdout.take().unwrap())
            .read_line(&mut number)
            .unwrap();
        let display = format!(":{}", number.trim());
        let (x, _) = x11rb::connect(Some(&display)).unwrap();
        let root = x.setup().roots[0].root;

        let home =
            std::env::temp_dir().join(format!("sanderling-passkey-{name}-{}", std::process::id()));
        std::fs::create_dir_all(home.join("sanderling")).unwrap();
        let settings = format!("{{\"appearance\":\"{appearance}\"}}");
        std::fs::write(home.join("sanderling/settings.json"), settings).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, said) = channel();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let sender = sender.clone();
                thread::spawn(move || answer(stream, &sender));
            }
        });
        let program = std::env::var("SANDERLING_PROGRAM");
        let program = program.unwrap_or_else(|_| env!("CARGO_BIN_EXE_sanderling").into());
        let browser = Command::new(program)
            .arg(format!("http://localhost:{port}/"))
            .env("DISPLAY", &display)
            .env_remove("WAYLAND_DISPLAY")
            .env("HOME", &home)
            .env("XDG_DATA_HOME", &home)
            .env("SANDERLING_USAGE", "0")
            .env("NO_PROXY", "localhost,127.0.0.1")
            .env("no_proxy", "localhost,127.0.0.1")
            .env("WINIT_X11_SCALE_FACTOR", "2")
            .spawn()
            .unwrap();
        let person = Self {
            screen,
            browser,
            x,
            root,
            home,
            said,
        };
        person.arrange();
        person
    }

    /// There is no window manager to give the window its place and the keyboard.
    fn arrange(&self) {
        let start = Instant::now();
        let window = loop {
            assert!(start.elapsed() < TIMEOUT, "there is no window");
            let children = self
                .x
                .query_tree(self.root)
                .unwrap()
                .reply()
                .unwrap()
                .children;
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
        let place = ConfigureWindowAux::new()
            .x(0)
            .y(0)
            .width(u32::from(SIZE.0))
            .height(u32::from(SIZE.1));
        self.x.configure_window(window, &place).unwrap();
        self.x
            .set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME)
            .unwrap();
        self.x.sync().unwrap();
    }

    fn fake(&self, kind: u8, detail: u8, (x, y): (i16, i16)) {
        self.x
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)
            .unwrap();
        self.x.sync().unwrap();
    }

    fn press(&self, key: u8) {
        self.fake(xproto::KEY_PRESS_EVENT, key, (0, 0));
        self.fake(xproto::KEY_RELEASE_EVENT, key, (0, 0));
        thread::sleep(Duration::from_millis(60));
    }

    fn type_pin(&self) {
        PIN.iter().for_each(|key| self.press(*key));
        self.press(ENTER);
    }

    /// On the page, far from the window with the questions.
    fn click_page(&self) {
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, (200, 1100));
        thread::sleep(Duration::from_millis(100));
        self.fake(xproto::BUTTON_PRESS_EVENT, 1, (0, 0));
        self.fake(xproto::BUTTON_RELEASE_EVENT, 1, (0, 0));
    }

    fn hear(&self, expected: &str) {
        match self.said.recv_timeout(TIMEOUT) {
            Ok(text) if text == expected => {}
            other => {
                self.keep("failed");
                panic!("the page said {other:?}, not {expected:?}");
            }
        }
    }

    fn picture(&self) -> image::RgbImage {
        let (width, height) = SIZE;
        let image = self
            .x
            .get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, width, height, !0);
        let data = image.unwrap().reply().unwrap().data;
        let pixels = data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[b, g, r, _]| [*r, *g, *b])
            .collect();
        image::RgbImage::from_raw(width.into(), height.into(), pixels).unwrap()
    }

    fn keep(&self, name: &str) {
        if let Some(folder) = std::env::var_os("SANDERLING_PICTURES") {
            self.picture()
                .save(Path::new(&folder).join(format!("{name}.png")))
                .unwrap();
        }
    }

    /// Waits until the window is there and takes answers.
    fn sees_question(&self) {
        let start = Instant::now();
        // The page has nothing but its background there.
        let is_covered = || {
            let picture = self.picture();
            picture.get_pixel(800, 480) != picture.get_pixel(800, 1150)
        };
        while !is_covered() {
            if start.elapsed() > TIMEOUT {
                self.keep("failed");
                panic!("there is no question");
            }
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(CALM);
    }

    fn file(&self) -> PathBuf {
        self.home.join("sanderling/profile/passkeys.json")
    }
}

#[test]
#[ignore = "needs Xvfb"]
fn escape_refuses() {
    let person = Person::new("refused", "light");
    person.hear(&format!(
        "own {}",
        std::env::var_os("SANDERLING_HAS_KEYRING").is_some()
    ));
    person.click_page();
    person.sees_question();
    person.keep("devices");
    // The security key is the last one.
    (0..2).for_each(|_| person.press(DOWN));
    person.press(ENTER);
    thread::sleep(CALM);
    person.keep("plug-in");
    person.press(ESCAPE);
    person.hear("NotAllowedError");
    assert!(!person.file().exists());
}

#[test]
#[ignore = "needs Xvfb and a keyring"]
fn made_and_used_on_this_computer() {
    if std::env::var_os("SANDERLING_HAS_KEYRING").is_none() {
        return;
    }
    let person = Person::new("own", "dark");
    person.hear("own true");
    person.click_page();
    person.sees_question();
    // Enter takes this computer, which is first.
    person.press(ENTER);
    thread::sleep(CALM);
    person.keep("new-pin");
    person.type_pin();
    thread::sleep(CALM);
    person.type_pin();
    person.hear("made platform");
    let file = std::fs::read(person.file()).unwrap();
    let name = b"ann@example.com";
    assert!(
        !file.windows(name.len()).any(|part| part == name),
        "it is not encrypted"
    );

    person.click_page();
    person.sees_question();
    person.keep("which");
    person.press(ENTER);
    thread::sleep(CALM);
    person.keep("pin");
    person.type_pin();
    person.hear("right true");
}

/// Whether phones can read it, the picture shows.
#[test]
#[ignore = "needs Xvfb and Bluetooth"]
fn a_code_for_the_phone() {
    if std::env::var_os("SANDERLING_HAS_BLUETOOTH").is_none() {
        return;
    }
    let person = Person::new("code", "dark");
    person.hear(&format!(
        "own {}",
        std::env::var_os("SANDERLING_HAS_KEYRING").is_some()
    ));
    person.click_page();
    person.sees_question();
    // The phone is the one before the last.
    (0..2).for_each(|_| person.press(DOWN));
    person.press(UP);
    person.press(ENTER);
    thread::sleep(CALM * 2);
    person.keep("code");
    person.press(ESCAPE);
    person.hear("NotAllowedError");
}
