//! Leaving a page with something that is not saved, in the real program, on a screen that nobody
//! sees. It needs Xvfb and the system's libraries for drawing, and is left out without them:
//! `cargo test --release --test leaving -- --ignored`.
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
const CONTROL: u8 = 37;
const SHIFT: u8 = 50;
const ALT: u8 = 64;
const LEFT: u8 = 113;
const F5: u8 = 71;
const W: u8 = 25;
const N: u8 = 57;

/// Shows one message after the other once someone wants to leave.
const CLINGY: &str = "<!DOCTYPE html><title>Clingy</title>
    <body style='background: #eef; font: 18px sans-serif; margin: 40px'><h1>Clingy</h1><script>
    const say = text => fetch('/say', { method: 'POST', body: text });
    onclick = () => say('click');
    onbeforeunload = event => {
        event.preventDefault();
        setTimeout(() => { for (;;) alert('Stay!'); });
    };
    onpageshow = () => say('at ' + location.pathname);
    </script>";

/// Always says that it has something to lose, and counts the clicks since it was loaded. N goes on.
const PAGE: &str = "<!DOCTYPE html><title>Form</title>
    <body style='background: #eef; font: 18px sans-serif; margin: 40px'><h1>Form</h1><script>
    const say = text => fetch('/say', { method: 'POST', body: text });
    let clicks = 0;
    onclick = () => say('click ' + ++clicks);
    onkeydown = event => { if (event.key === 'n') location = '/next'; };
    onbeforeunload = event => event.preventDefault();
    onpageshow = () => say('at ' + location.pathname);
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
        "/" | "/next" => PAGE,
        "/clingy" => CLINGY,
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
    fn new(path: &str) -> Self {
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

        let home = std::env::temp_dir().join(format!(
            "sanderling-leaving{}-{}",
            path.replace('/', "-"),
            std::process::id()
        ));
        std::fs::create_dir_all(home.join("sanderling")).unwrap();
        let settings = home.join("sanderling/settings.json");
        std::fs::write(settings, r#"{"appearance":"light"}"#).unwrap();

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
            .arg(format!("http://localhost:{port}{path}"))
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

    /// With Control or Alt.
    fn press_with(&self, held: u8, key: u8) {
        self.fake(xproto::KEY_PRESS_EVENT, held, (0, 0));
        self.press(key);
        self.fake(xproto::KEY_RELEASE_EVENT, held, (0, 0));
    }

    /// On the page, far from the questions.
    fn click_page(&self) {
        self.click((200, 1100));
    }

    fn click(&self, place: (i16, i16)) {
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, place);
        thread::sleep(Duration::from_millis(100));
        self.fake(xproto::BUTTON_PRESS_EVENT, 1, (0, 0));
        self.fake(xproto::BUTTON_RELEASE_EVENT, 1, (0, 0));
    }

    fn sees_the_end(&mut self) {
        let start = Instant::now();
        while self.browser.try_wait().unwrap().is_none() {
            if start.elapsed() > TIMEOUT {
                self.keep("failed");
                panic!("the window does not close");
            }
            thread::sleep(Duration::from_millis(50));
        }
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

    /// Does something after which there is a question, and waits until it takes answers.
    fn is_asked_after(&self, name: &str, action: impl FnOnce()) {
        let before = self.picture();
        action();
        let start = Instant::now();
        let top = |picture: &image::RgbImage| {
            let middle = picture.rows().skip(200).take(600);
            middle
                .flat_map(|row| row.skip(500).take(600).copied())
                .collect::<Vec<_>>()
        };
        while top(&self.picture()) == top(&before) {
            if start.elapsed() > TIMEOUT {
                self.keep("failed");
                panic!("there is no question after {name}");
            }
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(CALM);
        self.keep(name);
    }
}

#[test]
#[ignore = "needs Xvfb"]
fn pages_with_something_unsaved() {
    let mut person = Person::new("/");
    person.hear("at /");
    // Nobody has done anything with the page, so it is not heard.
    person.press(F5);
    person.hear("at /");

    person.click_page();
    person.hear("click 1");
    person.is_asked_after("reload", || person.press(F5));
    person.press(ESCAPE);
    thread::sleep(CALM);
    person.click_page();
    person.hear("click 2");
    person.is_asked_after("reload", || person.press(F5));
    person.press(ENTER);
    person.hear("at /");

    // The page goes by itself.
    person.click_page();
    person.hear("click 1");
    person.is_asked_after("link", || person.press(N));
    person.press(ESCAPE);
    thread::sleep(CALM);
    person.click_page();
    person.hear("click 2");
    person.is_asked_after("link", || person.press(N));
    person.press(ENTER);
    person.hear("at /next");

    person.click_page();
    person.hear("click 1");
    person.is_asked_after("back", || person.press_with(ALT, LEFT));
    person.press(ESCAPE);
    thread::sleep(CALM);
    person.click_page();
    person.hear("click 2");
    person.is_asked_after("back", || person.press_with(ALT, LEFT));
    person.press(ENTER);
    person.hear("at /");

    person.click_page();
    let _ = person.said.recv_timeout(TIMEOUT);
    person.is_asked_after("close", || person.press_with(CONTROL, W));
    person.press(ESCAPE);
    thread::sleep(CALM);
    person.click_page();
    assert!(
        person
            .said
            .recv_timeout(TIMEOUT)
            .unwrap()
            .starts_with("click")
    );
    person.is_asked_after("close", || person.press_with(CONTROL, W));
    person.press(ENTER);
    person.sees_the_end();
}

/// Whoever wants to close a tab or a window twice, does.
#[test]
#[ignore = "needs Xvfb"]
fn no_page_can_hold_on_to_its_tab() {
    // Ctrl+W closes the tab, which is the last. Ctrl+Shift+W and the cross close the window.
    for way in ["tab", "window", "cross"] {
        let mut person = Person::new("/clingy");
        person.hear("at /clingy");
        person.click_page();
        person.hear("click");
        let close = || match way {
            "tab" => person.press_with(CONTROL, W),
            "window" => {
                person.fake(xproto::KEY_PRESS_EVENT, SHIFT, (0, 0));
                person.press_with(CONTROL, W);
                person.fake(xproto::KEY_RELEASE_EVENT, SHIFT, (0, 0));
            }
            _ => person.click((1553, 40)),
        };
        person.is_asked_after(&format!("clingy-{way}"), close);
        // The page's own message can come up to a second before the question, which then stays for a
        // moment whatever is pressed, as that can be a double click.
        thread::sleep(Duration::from_secs(1));
        close();
        person.sees_the_end();
    }
}
