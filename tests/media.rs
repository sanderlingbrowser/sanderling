//! Plays video and sound: files, and what a page appends to a media source, as YouTube does. All
//! in one test, because a process can have only one Servo.
//!
//! On Linux it needs FFmpeg's libraries. Without them it only checks that nothing hangs.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, MouseButton,
    MouseButtonAction, MouseButtonEvent, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(40);
const SIZE: u32 = 400;
/// One that may play sound without a click. Our server is also the proxy that leads there.
const SITE: &str = "http://www.twitch.tv";

macro_rules! file {
    ($name:literal) => {
        &include_bytes!(concat!("../media/tests/files/", $name))[..]
    };
}

fn file(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/media.html" => ("text/html", include_bytes!("pages/media.html")),
        "/index-first.mp4" => ("video/mp4", file!("index-first.mp4")),
        "/index-last.mp4" => ("video/mp4", file!("index-last.mp4")),
        // Its fragments count from the start of the file.
        "/absolute.mp4" => ("video/mp4", file!("absolute.mp4")),
        "/both.webm" => ("video/webm", file!("both.webm")),
        "/alpha.webm" => ("video/webm", file!("alpha.webm")),
        "/tone.mp3" => ("audio/mpeg", file!("tone.mp3")),
        "/tone.ogg" => ("audio/ogg", file!("tone.ogg")),
        "/tone.wav" => ("audio/wav", file!("tone.wav")),
        "/video.frag.mp4" => ("video/mp4", file!("video.frag.mp4")),
        "/large.frag.mp4" => ("video/mp4", file!("large.frag.mp4")),
        "/audio.frag.mp4" => ("audio/mp4", file!("audio.frag.mp4")),
        _ => return None,
    })
}

fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/media.html", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let mut path = String::new();
    let mut start = None;
    while let Some(line) = lines.next() {
        let line = line?.to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        // For `SITE` we are the proxy, and play the site as well.
        if line.starts_with("connect ") {
            while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
            write!(stream, "HTTP/1.1 200 OK\r\n\r\n")?;
            continue;
        }
        if path.is_empty() {
            path = line.split(' ').nth(1).unwrap_or("/").to_owned();
        }
        if let Some(range) = line.strip_prefix("range: bytes=") {
            start = range.split('-').next().and_then(|start| start.parse().ok());
        }
    }
    let Some((kind, body)) = file(&path) else {
        return write!(
            stream,
            "HTTP/1.1 404 No\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
    };
    let from = start.unwrap_or(0).min(body.len());
    let range = format!("bytes {from}-{}/{}", body.len() - 1, body.len());
    let (status, range) = match start {
        Some(_) => ("206 Partial Content", format!("Content-Range: {range}\r\n")),
        None => ("200 OK", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {kind}\r\n{range}\
         Content-Length: {}\r\n\r\n",
        body.len() - from
    )?;
    // In pieces, as from a real network.
    for piece in body[from..].chunks(16_000) {
        stream.write_all(piece)?;
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

struct Page;

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

/// Prints what the decoders have to say.
struct Complaints;

impl log::Log for Complaints {
    fn enabled(&self, about: &log::Metadata) -> bool {
        about.target().starts_with("sanderling_media")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{}: {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

/// What the threads of players do, for when one hangs. Only Macs have a tool for it by themselves.
fn print_media_stacks() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let process = std::process::id().to_string();
    let Ok(stacks) = std::process::Command::new("sample").args([&process, "1", "-file", "/dev/stdout"]).output()
    else {
        return;
    };
    let errors = String::from_utf8_lossy(&stacks.stderr).into_owned();
    let stacks = String::from_utf8_lossy(&stacks.stdout).into_owned();
    println!("{} lines about threads. {errors}", stacks.lines().count());
    // Each thread begins with a line such as "    812 Thread_1234: Video".
    let mut wanted = false;
    for line in stacks.lines() {
        if line.contains(" Thread_") {
            wanted = ["Video", "Sound", "Player", "Media"].iter().any(|name| line.contains(name));
        }
        if wanted {
            println!("{line}");
        }
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    context: Rc<SoftwareRenderingContext>,
}

impl Browser {
    fn title(&self) -> String {
        self.webview.page_title().unwrap_or_default()
    }

    fn run(&self, test: &str) {
        println!("{test}");
        // GitHub's Macs wake a waiting thread up to 0.1 s late, and the sound's clock goes on in steps as long.
        let margin = if cfg!(target_os = "macos") { 0.25 } else { 0.08 };
        let script = format!("window.clockMargin = {margin}; document.title = 'running'; run({test})");
        self.webview.evaluate_javascript(script, |_| {});
        let start = Instant::now();
        while !["passed", "failed"]
            .iter()
            .any(|end| self.title().starts_with(end))
        {
            if start.elapsed() >= TIMEOUT {
                print_media_stacks();
            }
            assert!(
                start.elapsed() < TIMEOUT,
                "timed out: {test}, title {:?}, {:?}",
                self.title(),
                self.state()
            );
            self.turn();
        }
        assert_eq!(self.title(), "passed", "{test}");
        self.webview
            .evaluate_javascript("document.title = 'media'", |_| {});
        self.wait("media");
    }

    /// What the page knows of its film, for when a test fails.
    fn state(&self) -> Option<String> {
        let script = "(() => { const film = document.querySelector('video, audio');
            return `${location} ${document.readyState}, seen: ${seen}, ` + (film
                ? `ready ${film.readyState}, network ${film.networkState}, at ${film.currentTime}, `
                    + `error ${film.error?.message}`
                : 'no film') })()";
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        self.webview.evaluate_javascript(script, move |value| {
            *result.borrow_mut() = Some(format!("{value:?}"));
        });
        let start = Instant::now();
        while answer.borrow().is_none() && start.elapsed() < Duration::from_secs(5) {
            self.turn();
        }
        answer.take()
    }

    fn wait(&self, title: &str) {
        let start = Instant::now();
        while self.title() != title {
            assert!(
                start.elapsed() < TIMEOUT,
                "no title {title}: {}",
                self.title()
            );
            self.turn();
        }
    }

    fn click(&self) {
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let point = DevicePoint::new(300.0, 300.0).into();
            let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
            self.webview
                .notify_input_event(InputEvent::MouseButton(event));
        }
        let end = Instant::now() + Duration::from_millis(200);
        while Instant::now() < end {
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    /// What is on screen, and not only what a canvas would get. See `checkStripes`.
    fn check_screen(&self) {
        let size = SIZE as i32;
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size, size),
        );
        let image = self.context.read_to_image(area).unwrap();
        for (x, expected) in [(20, [255, 0, 0]), (62, [0, 255, 0]), (135, [255, 255, 0])] {
            let color = [0, 1, 2].map(|part| {
                let mut values: Vec<u8> = (40..180).map(|y| image.get_pixel(x, y)[part]).collect();
                values.sort();
                values[70]
            });
            assert!(
                (0..3).all(|part| color[part].abs_diff(expected[part]) <= 12),
                "{color:?} instead of {expected:?} at {x}"
            );
        }
    }

    /// The page behind the video is blue.
    fn check_see_through(&self) {
        let size = SIZE as i32;
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size, size),
        );
        let image = self.context.read_to_image(area).unwrap();
        for (x, expected) in [(40, [255, 0, 0]), (120, [128, 0, 127]), (250, [0, 0, 255])] {
            let color = image.get_pixel(x, 90);
            assert!(
                (0..3).all(|part| color[part].abs_diff(expected[part]) <= 12),
                "{color:?} instead of {expected:?} at {x}"
            );
        }
    }
}

#[test]
fn video_and_sound_play() {
    log::set_logger(&Complaints).unwrap();
    log::set_max_level(log::LevelFilter::Warn);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    context.make_current().unwrap();
    let address = serve();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: address.join("/").unwrap().into(),
            network_https_proxy_uri: address.join("/").unwrap().into(),
            network_http_no_proxy: "127.0.0.1".into(),
            ..Preferences::default()
        })
        .build();
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(Rc::new(Page))
        .url(address)
        .build();
    let mut browser = Browser {
        servo,
        webview,
        context,
    };
    browser.wait("media");
    if !sanderling_media::Type::parse("video/mp4; codecs=avc1.64001e").can_append() {
        println!("There are no codecs here");
        return;
    }
    // One test many times, for faults that show only sometimes: "source*60".
    if let Ok(only) = std::env::var("SANDERLING_MEDIA_ONLY") {
        let (name, times) = only.split_once('*').expect("a name, * and how often");
        for _ in 0..times.parse().unwrap() {
            browser.run(&format!("'{name}'"));
        }
        return;
    }
    for name in [
        "index-first.mp4",
        "index-last.mp4",
        "absolute.mp4",
        "both.webm",
    ] {
        browser.run(&format!("'file', '{name}'"));
        // Windows Server has no decoder for VP9, see the page.
        if name != "both.webm"
            || sanderling_media::Type::parse("video/webm; codecs=vp9").can_append()
        {
            browser.check_screen();
        }
    }
    if sanderling_media::Type::parse("video/webm; codecs=vp9").can_append() {
        browser.run("'seeThrough'");
        browser.check_see_through();
    }
    for name in ["tone.mp3", "tone.ogg", "tone.wav"] {
        browser.run(&format!("'sound', '{name}'"));
    }
    browser.run("'refusals'");
    browser.run("'source'");
    // VideoToolbox sometimes takes 2.5 s for a single picture on GitHub's virtual Macs.
    let patience = if cfg!(target_os = "macos") { 6000 } else { 500 };
    browser.run(&format!("'jumps', {patience}"));
    browser.run("'sourceErrors'");
    browser.run("'pageLoad'");
    browser.run("'webAudio'");
    browser.click();
    browser.run("'webAudioAfterClick'");

    let open = |is_hidden: bool| {
        let page = WebViewBuilder::new(&browser.servo, browser.context.clone())
            .delegate(Rc::new(Page))
            .url(Url::parse(&format!("{SITE}/media.html")).unwrap())
            .build();
        if is_hidden {
            page.hide();
        }
        page
    };
    let (shown, hidden) = (open(false), open(true));
    browser.webview = shown;
    browser.wait("media");
    browser.run("'soundWithoutClick'");
    browser.webview = hidden;
    browser.wait("media");
    browser.run("'soundWaits'");
    browser.webview.show();
    browser.run("'soundOnceShown'");
}
