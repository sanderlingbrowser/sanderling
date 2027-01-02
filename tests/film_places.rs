//! Checks that films go on where they were after their page has been let go and loaded again, as
//! happens to a tab that sleeps. All in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

#[allow(dead_code)]
#[path = "../src/film_places.rs"]
mod film_places;

const TIMEOUT: Duration = Duration::from_secs(30);
/// Two sounds of different length, which every system can play: 12 and 9 seconds.
const LENGTHS: [u32; 2] = [12, 9];
/// `late` comes from a script after the page has loaded, first with another film, as with an
/// advertisement. The address of `first` changes with each visit.
const PAGE: &str = r#"<!DOCTYPE html>
<video id=first muted></video><video id=round muted loop src="9.wav"></video><script>
  first.src = "12.wav?key=" + Math.random();
  setTimeout(() => {
    const late = document.createElement("video");
    late.id = "late";
    late.muted = true;
    late.src = "12.wav";
    late.onloadedmetadata = () => {
      late.onloadedmetadata = null;
      setTimeout(() => {
        window.before = late.currentTime;
        late.src = "9.wav";
      }, 200);
    };
    document.body.append(late);
  }, 300);
</script>"#;

/// A quiet sound of so many seconds: 8,000 samples of a byte for each.
fn sound(seconds: u32) -> Vec<u8> {
    let length = 8000 * seconds;
    let mut sound = b"RIFF".to_vec();
    sound.extend((36 + length).to_le_bytes());
    sound.extend(b"WAVEfmt ");
    sound.extend(16u32.to_le_bytes());
    sound.extend([1, 0, 1, 0]);
    sound.extend(8000u32.to_le_bytes());
    sound.extend(8000u32.to_le_bytes());
    sound.extend([1, 0, 8, 0]);
    sound.extend(b"data");
    sound.extend(length.to_le_bytes());
    sound.resize(sound.len() + length as usize, 128);
    sound
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut first = String::new();
    let mut reader = BufReader::new(stream.try_clone()?);
    reader.read_line(&mut first)?;
    let mut start = None;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if let Some(range) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
            start = range.split('-').next().and_then(|start| start.parse().ok());
        }
        if line.trim().is_empty() {
            break;
        }
    }
    let seconds = LENGTHS.into_iter().find(|length| first.contains(&format!("/{length}.wav")));
    let (kind, body) = match seconds {
        Some(seconds) => ("audio/wav", sound(seconds)),
        None => ("text/html", PAGE.into()),
    };
    let start = start.unwrap_or(0usize).min(body.len());
    let status = if start > 0 {
        let length = body.len();
        format!("206 Partial Content\r\nContent-Range: bytes {start}-{}/{length}", length - 1)
    } else {
        "200 OK".into()
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nAccept-Ranges: bytes\r\n\
         Cache-Control: no-store\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len() - start
    )?;
    stream.write_all(&body[start..])
}

struct Page;

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn run(&self, script: &str) -> JSValue {
        let answer = Rc::new(RefCell::new(None));
        let place = answer.clone();
        self.webview
            .evaluate_javascript(script, move |result| *place.borrow_mut() = Some(result));
        self.wait_until(script, || answer.borrow().is_some());
        let answer = answer.borrow_mut().take().unwrap();
        answer.unwrap()
    }

    fn wait_for(&self, script: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while self.run(script) != JSValue::Boolean(true) {
            let state = self.run(
                "JSON.stringify([...document.querySelectorAll('video')].map((film) =>
                    [film.id, film.currentTime, film.duration, film.paused, film.readyState]))",
            );
            assert!(Instant::now() < deadline, "timed out: {script}: {state:?}");
        }
    }

    fn load(&self, url: &Url) {
        self.webview.load(url.clone());
        self.wait_until("the page", || {
            self.webview.url().as_ref() == Some(url)
                && self.webview.load_status() == LoadStatus::Complete
        });
        self.wait_for("document.readyState === 'complete'");
    }
}

#[test]
fn films_go_on_where_they_were() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(|| answer(stream));
        }
    });
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 300)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let webview = WebViewBuilder::new(&servo, context).delegate(Rc::new(Page)).build();
    let browser = Browser { servo, webview };

    // One plays, one waits in the middle, and one goes round and round.
    browser.load(&url);
    browser.wait_for("!!window.late && late.duration < 10 && first.duration > 11 && round.duration > 8");
    browser.run("first.currentTime = 5; round.currentTime = 6; late.currentTime = 7; first.play(); 1");
    browser.wait_for("first.currentTime > 5.2 && !first.seeking && late.currentTime === 7 && !late.seeking");
    let JSValue::String(places) = browser.run(film_places::PLACES) else {
        panic!("no places");
    };
    assert_eq!(places.matches("\"source\"").count(), 2, "{places}");

    browser.load(&Url::parse("about:blank").unwrap());
    browser.load(&url);
    let script = film_places::put_back(&places).unwrap();
    browser.run(&format!("{script}; 1"));
    browser.wait_for("first.currentTime > 5.4 && !first.paused");
    browser.wait_for("!!window.late && late.duration < 10 && late.currentTime === 7 && late.paused");
    // What had the element before `late` was as long as `first`, but had no place of its own left.
    assert_eq!(browser.run("window.before === 0 && round.currentTime === 0"), JSValue::Boolean(true));
}
