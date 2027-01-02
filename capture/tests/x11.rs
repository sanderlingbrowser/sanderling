//! Captures a screen that this starts for itself, with windows of known colors. It needs `Xvfb`
//! and does nothing where that is missing.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use sanderling_capture::{Layout, Picture, Problem, Screen, Source, SourceKind, Wish, sources};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const RED: u32 = 0xff0000;
const BLUE: u32 = 0x0000ff;
const GREEN: u32 = 0x00ff00;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start() -> Option<Server> {
    let mut server = Command::new("Xvfb")
        .args([
            "-displayfd",
            "1",
            "-screen",
            "0",
            "800x600x24",
            "-nolisten",
            "tcp",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut number = String::new();
    BufReader::new(server.stdout.take()?)
        .read_line(&mut number)
        .ok()?;
    let server = Server(server);
    // SAFETY: this test is alone in its program, and has no other thread yet.
    unsafe {
        std::env::set_var("DISPLAY", format!(":{}", number.trim()));
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::remove_var("SANDERLING_PRETEND_DEVICES");
    }
    Some(server)
}

fn window(connection: &RustConnection, x: i16, y: i16, color: u32, title: &str) -> Window {
    let screen = &connection.setup().roots[0];
    let window = connection.generate_id().unwrap();
    let about = CreateWindowAux::new().background_pixel(color);
    let class = WindowClass::INPUT_OUTPUT;
    connection
        .create_window(24, window, screen.root, x, y, 300, 200, 0, class, 0, &about)
        .unwrap();
    let (name, kind) = (AtomEnum::WM_NAME, AtomEnum::STRING);
    connection
        .change_property8(PropMode::REPLACE, window, name, kind, title.as_bytes())
        .unwrap();
    connection.map_window(window).unwrap();
    connection.sync().unwrap();
    window
}

fn open(source: &Source, wish: Wish) -> (Screen, Receiver<Picture>, Receiver<Problem>) {
    let (sender, pictures) = channel();
    let (send_end, end) = channel();
    let screen = Screen::open(
        &source.id,
        wish,
        false,
        move |picture| drop(sender.send(picture)),
        move |problem| drop(send_end.send(problem)),
    );
    (screen.unwrap(), pictures, end)
}

fn pixel(picture: &Picture, x: u32, y: u32) -> u32 {
    assert_eq!(picture.layout, Layout::Bgra);
    assert_eq!(
        picture.data.len(),
        (picture.width * picture.height * 4) as usize
    );
    let at = ((y * picture.width + x) * 4) as usize;
    assert_eq!(picture.data[at + 3], 255);
    u32::from_le_bytes([
        picture.data[at],
        picture.data[at + 1],
        picture.data[at + 2],
        0,
    ])
}

/// Waits for a picture that is as wanted.
fn until(pictures: &Receiver<Picture>, is_it: impl Fn(&Picture) -> bool) -> Picture {
    for _ in 0..200 {
        let picture = pictures.recv_timeout(Duration::from_secs(5)).unwrap();
        if is_it(&picture) {
            return picture;
        }
    }
    panic!("no such picture");
}

#[test]
fn screens_and_windows() {
    let Some(_server) = start() else {
        return eprintln!("there is no Xvfb");
    };
    let (connection, _) = x11rb::connect(None).unwrap();
    let below = window(&connection, 50, 40, RED, "below");
    let above = window(&connection, 200, 100, BLUE, "above");

    let list = sources(true).unwrap();
    let kinds: Vec<_> = list
        .iter()
        .map(|source| (source.kind, &*source.title))
        .collect();
    assert_eq!(kinds[0], (SourceKind::Screen, "Screen"));
    assert!(kinds.contains(&(SourceKind::Window, "below")));
    assert!(kinds.contains(&(SourceKind::Window, "above")));
    let find = |title| list.iter().find(|source| source.title == title).unwrap();
    for source in &list {
        let preview = source.preview.as_ref().unwrap();
        assert!(preview.width <= 320 && preview.height <= 320);
        assert!(!source.system_asks);
    }
    let preview = find("Screen").preview.as_ref().unwrap();
    assert_eq!((preview.width, preview.height), (320, 240));
    assert_eq!(pixel(preview, 30, 30), RED);

    let whole = Wish {
        width: 4000,
        height: 4000,
        frame_rate: 30.0,
    };
    let (screen, pictures, _) = open(find("Screen"), whole);
    assert_eq!(screen.kind(), Some(SourceKind::Screen));
    let picture = until(&pictures, |_| true);
    assert_eq!((picture.width, picture.height), (800, 600));
    assert_eq!(pixel(&picture, 60, 50), RED);
    assert_eq!(pixel(&picture, 49, 50), 0);
    assert_eq!(pixel(&picture, 210, 110), BLUE);
    assert_eq!(pixel(&picture, 499, 299), BLUE);
    // It sees changes, and otherwise sends only one a second.
    let more = pictures.recv_timeout(Duration::from_millis(500));
    assert!(more.is_err(), "nothing has changed");
    let change = ChangeWindowAttributesAux::new().background_pixel(GREEN);
    connection.change_window_attributes(above, &change).unwrap();
    connection.clear_area(false, above, 0, 0, 0, 0).unwrap();
    connection.sync().unwrap();
    until(&pictures, |picture| pixel(picture, 210, 110) == GREEN);
    drop(screen);
    pictures.iter().for_each(drop);

    let half = Wish {
        width: 400,
        height: 4000,
        frame_rate: 10.0,
    };
    let (screen, pictures, _) = open(find("Screen"), half);
    let picture = until(&pictures, |_| true);
    assert_eq!((picture.width, picture.height), (400, 300));
    assert_eq!(pixel(&picture, 30, 25), RED);
    drop(screen);

    // A window that another covers shows only itself.
    let (screen, pictures, end) = open(find("below"), whole);
    assert_eq!(screen.kind(), Some(SourceKind::Window));
    let picture = until(&pictures, |picture| pixel(picture, 290, 190) == RED);
    assert_eq!((picture.width, picture.height), (300, 200));
    assert_eq!(pixel(&picture, 0, 0), RED);
    let size = ConfigureWindowAux::new().width(400).height(260);
    connection.configure_window(below, &size).unwrap();
    connection.sync().unwrap();
    until(&pictures, |picture| {
        (picture.width, picture.height) == (400, 260)
    });
    assert!(end.try_recv().is_err());
    connection.destroy_window(below).unwrap();
    connection.sync().unwrap();
    let problem = end.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(problem, Problem::NotFound);
    drop(screen);

    let gone = Screen::open(&find("below").id, whole, false, |_| {}, |_| {});
    assert_eq!(gone.err(), Some(Problem::NotFound));
    let root = connection.setup().roots[0].root;
    let other = Screen::open(&format!("x11-window:{root}"), whole, false, |_| {}, |_| {});
    assert_eq!(other.err(), Some(Problem::NotFound));
}
