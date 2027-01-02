//! Adds an API key for a large model in the real program, on a screen that nobody sees, with a made-up
//! key and without any server. It needs Xvfb, and a browser with the feature `test-updates`:
//! `cargo test --release --features test-updates --test own_key -- --ignored`.
//!
//! `SANDERLING_PICTURES` is a folder for pictures of what the user sees.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
const BACKSPACE: u8 = 22;
const GOOD: &str = "sk-ant-api03-made-up-made-up-made-up-made-up-good";

struct Person {
    screen: Child,
    browser: Child,
    x: RustConnection,
    root: xproto::Window,
    home: PathBuf,
}

impl Drop for Person {
    fn drop(&mut self) {
        for child in [&mut self.browser, &mut self.screen] {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Person {
    fn new(appearance: &str) -> Self {
        Self::with(appearance, None)
    }

    /// `wishes` is the folder for comparing models.
    fn with(appearance: &str, wishes: Option<&Path>) -> Self {
        let mut screen = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", &format!("{}x{}x24", SIZE.0, SIZE.1)])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("this needs Xvfb");
        let mut number = String::new();
        BufReader::new(screen.stdout.take().unwrap()).read_line(&mut number).unwrap();
        let display = format!(":{}", number.trim());
        let (x, _) = x11rb::connect(Some(&display)).unwrap();
        let root = x.setup().roots[0].root;
        let name = format!("sanderling-own-key-{appearance}-{}", std::process::id());
        let home = std::env::temp_dir().join(name);
        std::fs::create_dir_all(home.join("sanderling")).unwrap();
        let settings = format!("{{\"appearance\":\"{appearance}\"}}");
        std::fs::write(home.join("sanderling/settings.json"), settings).unwrap();
        let browser = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .envs(wishes.map(|folder| ("SANDERLING_TEST_WISHES", folder)))
            .arg("about:blank")
            .env("DISPLAY", &display)
            .env_remove("WAYLAND_DISPLAY")
            .env("HOME", &home)
            .env("XDG_DATA_HOME", &home)
            .env("SANDERLING_USAGE", "0")
            .env("SANDERLING_TEST_LARGE_MODEL", "1")
            .env("WINIT_X11_SCALE_FACTOR", SCALE.to_string())
            .spawn()
            .unwrap();
        let person = Self { screen, browser, x, root, home };
        // There is no window manager to give the window its place and the keyboard.
        let window = person.wait("a window", || {
            let children = person.x.query_tree(root).unwrap().reply().unwrap().children;
            children.into_iter().find(|window| {
                let attributes = person.x.get_window_attributes(*window).unwrap().reply();
                let size = person.x.get_geometry(*window).unwrap().reply();
                attributes.is_ok_and(|it| it.map_state == xproto::MapState::VIEWABLE)
                    && size.is_ok_and(|size| size.width > 400)
            })
        });
        let place = ConfigureWindowAux::new().x(0).y(0).width(u32::from(SIZE.0)).height(u32::from(SIZE.1));
        person.x.configure_window(window, &place).unwrap();
        person.x.set_input_focus(InputFocus::POINTER_ROOT, window, x11rb::CURRENT_TIME).unwrap();
        person.x.sync().unwrap();
        thread::sleep(CALM * 2);
        person
    }

    fn wait<T>(&self, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(found) = look() {
                return found;
            }
            if start.elapsed() > TIMEOUT {
                self.keep("failed");
                panic!("there is not {what}");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn fake(&self, kind: u8, detail: u8, (x, y): (i16, i16)) {
        self.x.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).unwrap();
        self.x.sync().unwrap();
    }

    fn press(&self, key: u8) {
        self.fake(xproto::KEY_PRESS_EVENT, key, (0, 0));
        self.fake(xproto::KEY_RELEASE_EVENT, key, (0, 0));
        thread::sleep(Duration::from_millis(20));
    }

    fn write(&self, text: &str) {
        const SHIFT: u8 = 50;
        const ROWS: [(u8, &str); 4] =
            [(10, "1234567890-"), (24, "qwertyuiop"), (38, "asdfghjkl;"), (52, "zxcvbnm,./")];
        for letter in text.chars() {
            let (plain, is_upper) = if letter == ':' { (';', true) } else { (letter, false) };
            let code = ROWS.iter().find_map(|(first, row)| Some(first + row.find(plain)? as u8));
            if is_upper {
                self.fake(xproto::KEY_PRESS_EVENT, SHIFT, (0, 0));
            }
            self.press(code.expect("there is a key for it"));
            if is_upper {
                self.fake(xproto::KEY_RELEASE_EVENT, SHIFT, (0, 0));
            }
        }
    }

    /// At a place in pixels of a screen without scaling.
    fn click(&self, x: i32, y: i32) {
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, ((x * SCALE) as i16, (y * SCALE) as i16));
        thread::sleep(Duration::from_millis(100));
        self.fake(xproto::BUTTON_PRESS_EVENT, 1, (0, 0));
        self.fake(xproto::BUTTON_RELEASE_EVENT, 1, (0, 0));
        thread::sleep(CALM);
    }

    fn keep(&self, name: &str) {
        let Some(folder) = std::env::var_os("SANDERLING_PICTURES") else { return };
        let (width, height) = SIZE;
        let image = self.x.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, width, height, !0);
        let data = image.unwrap().reply().unwrap().data;
        let pixels = data.as_chunks::<4>().0.iter().flat_map(|[b, g, r, _]| [*r, *g, *b]).collect();
        let image = image::RgbImage::from_raw(width.into(), height.into(), pixels).unwrap();
        image.save(Path::new(&folder).join(format!("{name}.png"))).unwrap();
    }

    fn file(&self) -> Option<Vec<u8>> {
        std::fs::read(self.home.join("sanderling/large-model")).ok()
    }
}

/// Whether any file in a folder has this text in it.
fn has_text(folder: &Path, text: &[u8]) -> bool {
    std::fs::read_dir(folder).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return has_text(&path, text);
        }
        std::fs::read(path).is_ok_and(|bytes| bytes.windows(text.len()).any(|part| part == text))
    })
}

fn add_key(appearance: &str) {
    let person = Person::new(appearance);
    person.click(500, 52);
    person.write("sanderling://settings/ai");
    person.press(ENTER);
    thread::sleep(CALM * 2);
    person.keep(&format!("{appearance}-1-no-key"));
    person.click(ADD.0, ADD.1);
    person.keep(&format!("{appearance}-2-window"));

    // No key, which nothing may send.
    person.write("my-password");
    person.press(ENTER);
    thread::sleep(CALM);
    person.keep(&format!("{appearance}-3-no-key"));
    assert!(person.file().is_none());
    for _ in 0.."my-password".len() {
        person.press(BACKSPACE);
    }
    // One that the server refuses.
    person.write(&GOOD.replace("good", "evil"));
    person.press(ENTER);
    thread::sleep(CALM);
    person.keep(&format!("{appearance}-4-refused"));
    assert!(person.file().is_none());
    for _ in 0..4 {
        person.press(BACKSPACE);
    }
    person.write("good");
    person.press(ENTER);
    let first = person.wait("a file with the key", || person.file());
    thread::sleep(CALM);
    person.keep(&format!("{appearance}-5-key"));
    for part in [GOOD.as_bytes(), b"made-up-made-up"] {
        assert!(!has_text(&person.home, part), "the key is somewhere unencrypted");
    }

    // The page asks for a feature, and only the browser's own question allows it.
    person.click(SWITCH.0, SWITCH.1);
    person.keep(&format!("{appearance}-6-question"));
    // The first Enter only shows what the second does.
    person.press(ENTER);
    thread::sleep(CALM);
    assert_eq!(person.file().as_ref(), Some(&first));
    person.press(ENTER);
    person.wait("an answer in the file", || person.file().filter(|file| *file != first));
    thread::sleep(CALM);
    person.keep(&format!("{appearance}-7-allowed"));
}

/// Asks the pretend server for two figures, and takes a second key before that.
#[test]
#[ignore = "needs Xvfb and the feature test-updates"]
fn comparing_models() {
    let folder = std::env::temp_dir().join(format!("sanderling-wishes-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("wishes.json"), r#"["a fox", "a boat"]"#).unwrap();
    std::fs::write(folder.join("instructions.txt"), "Draw.").unwrap();
    let person = Person::with("compare", Some(&folder));
    person.click(500, 52);
    person.write("sanderling://settings/ai");
    person.press(ENTER);
    thread::sleep(CALM * 2);
    let mut last = None;
    for (key, add) in [(GOOD, ADD), ("sk-proj-made-up-made-up-made-up-made-up-good", ADD_SECOND)] {
        person.click(add.0, add.1);
        person.write(key);
        person.press(ENTER);
        last = Some(person.wait("a file with the key", || {
            person.file().filter(|file| last.as_ref() != Some(file))
        }));
        thread::sleep(CALM * 2);
        person.keep(&format!("compare-{}", key.len()));
    }
    person.click(COMPARE.0, COMPARE.1);
    person.keep("compare-question");
    // The first Enter only shows what the second does.
    person.press(ENTER);
    thread::sleep(CALM);
    person.press(ENTER);
    thread::sleep(CALM);
    person.keep("compare-running");
    let results = folder.join("gpt-6.3-astra");
    person.wait("the second answer", || results.join("02.txt").exists().then_some(()));
    thread::sleep(CALM);
    person.keep("compare-done");
    let all: serde_json::Value =
        serde_json::from_slice(&std::fs::read(results.join("results.json")).unwrap()).unwrap();
    // 1,000 tokens at 8 dollars and 1,000 at 40 dollars a million.
    assert_eq!(all[1]["dollars"], 0.048);
    assert_eq!(all[1]["wish"], "a boat");
    let _ = std::fs::remove_dir_all(&folder);
}

const ADD: (i32, i32) = (1056, 340);
const ADD_SECOND: (i32, i32) = (1056, 391);
const COMPARE: (i32, i32) = (1080, 742);
const SWITCH: (i32, i32) = (1090, 627);

#[test]
#[ignore = "needs Xvfb and the feature test-updates"]
fn in_a_light_window() {
    add_key("light");
}

#[test]
#[ignore = "needs Xvfb and the feature test-updates"]
fn in_a_dark_window() {
    add_key("dark");
}
