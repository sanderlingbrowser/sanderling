//! Checks what pages hear about films: what plays well, and that protected ones do not. Then the
//! browser hears of it as well, to tell the user.
//!
//! Without FFmpeg's libraries, Linux has no H.264, and that part is left out.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(40);
const FILM: &[u8] = include_bytes!("../media/tests/files/video.frag.mp4");

/// The page runs what follows the `#`, and shows what that returns. Line breaks get lost on the way,
/// so there must be no `//` in it.
const PAGE: &str = r#"<!DOCTYPE html><title></title><script>
const name = (promise) => promise.then(() => "worked", (error) => error.name);
const event = (target, name) => new Promise((done) => target.addEventListener(name, done));
const run = Object.getPrototypeOf(async () => {}).constructor;
run(decodeURIComponent(location.hash.slice(1)))().then(
    (result) => document.title = "done: " + result,
    (error) => document.title = "done: failed: " + error);
</script>"#;

/// Names the kind of its pictures as a protected film does, and adds a box for the key.
fn protected() -> Vec<u8> {
    let mut film = FILM.to_vec();
    let place = |film: &[u8], name: &[u8]| film.windows(4).position(|kind| kind == name).unwrap();
    let start = place(&film, b"stsd");
    let entry = start + place(&film[start..], b"avc1");
    film[entry..entry + 4].copy_from_slice(b"encv");
    let key = b"\0\0\0\x0bpsshkey";
    let moov = place(&film, b"moov") - 4;
    let size = u32::from_be_bytes(film[moov..moov + 4].try_into().unwrap());
    film[moov..moov + 4].copy_from_slice(&(size + key.len() as u32).to_be_bytes());
    let end = moov + size as usize;
    film.splice(end..end, key.iter().copied());
    film
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let first = lines.next().and_then(Result::ok).unwrap_or_default();
                while lines
                    .next()
                    .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
                {}
                let (kind, body) = match first.split(' ').nth(1) {
                    Some("/film.mp4") => ("video/mp4", FILM.to_vec()),
                    Some("/protected.mp4") => ("video/mp4", protected()),
                    _ => ("text/html", PAGE.into()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\n\
                     Content-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

#[derive(Default)]
struct Heard {
    of_films: RefCell<Vec<bool>>,
}

impl WebViewDelegate for Heard {
    fn show_console_message(&self, _: WebView, _: servo::ConsoleLogLevel, message: String) {
        println!("{message}");
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_protected_media(&self, _: WebView, is_needed: bool) {
        self.of_films.borrow_mut().push(is_needed);
    }
}

/// What the script returns, and what the browser heard.
fn run(
    servo: &Servo,
    context: &Rc<SoftwareRenderingContext>,
    port: u16,
    script: &str,
    notices: usize,
) -> (String, Vec<bool>) {
    let heard = Rc::new(Heard::default());
    let mut url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    url.set_fragment(Some(&script.replace('%', "%25")));
    let view = WebViewBuilder::new(servo, context.clone())
        .url(url)
        .delegate(heard.clone())
        .build();
    let start = Instant::now();
    let mut done_at = None;
    loop {
        servo.spin_event_loop();
        let title = view.page_title().unwrap_or_default();
        // Notices take another way than the title, and can come after it. There must not be more
        // of them either.
        if let Some(result) = title.strip_prefix("done: ")
            && heard.of_films.borrow().len() >= notices
            && done_at.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(200)
        {
            return (result.to_owned(), heard.of_films.take());
        }
        assert!(start.elapsed() < TIMEOUT, "{script}: {title}");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn pages_hear_what_plays() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_webrtc_enabled: true,
            ..Preferences::default()
        })
        .build();
    let port = serve();
    let hear = |script: &str| run(&servo, &context, port, script, 1);
    let run = |script: &str| run(&servo, &context, port, script, 0);

    // What players ask before they choose a stream. We bring the decoder for VP8. Windows Server has
    // none for VP9, but all ways to ask have to agree on it.
    let (result, heard) = run(r#"
        const ask = async (type, contentType, width, height, framerate) => {
            const video = { contentType, width, height, framerate, bitrate: 2e6 };
            const info = await navigator.mediaCapabilities.decodingInfo({ type, video });
            return info.supported ? info.smooth ? "smooth" : "slow" : "no";
        };
        const sound = await navigator.mediaCapabilities.decodingInfo({ type: "media-source",
            audio: { contentType: 'audio/webm; codecs="opus"', channels: "2" } });
        const worker = new Worker(URL.createObjectURL(new Blob([`
            navigator.mediaCapabilities.decodingInfo({ type: "file",
                audio: { contentType: "audio/mpeg" } })
                .then((info) => postMessage(info.supported))`])));
        const answer = event(worker, "message");
        const vp9 = 'video/webm; codecs="vp09.00.51.08"';
        const hasVp9 = document.createElement("video").canPlayType(vp9) !== "";
        return [
            await ask("media-source", 'video/webm; codecs="vp8"', 640, 360, 30),
            await ask("media-source", 'video/webm; codecs="vp8"', 7680, 4320, 240),
            await ask("media-source", vp9, 640, 360, 30) === (hasVp9 ? "smooth" : "no"),
            await ask("media-source", vp9, 7680, 4320, 240) === (hasVp9 ? "slow" : "no"),
            MediaSource.isTypeSupported(vp9) === hasVp9,
            await ask("media-source", 'video/mp4; codecs="nonsense"', 640, 360, 30),
            await ask("webrtc", "video/VP8", 640, 360, 30),
            await ask("webrtc", 'video/webm; codecs="vp8"', 640, 360, 30).catch((e) => e.name),
            sound.supported && sound.smooth && sound.configuration.type,
            (await answer).data,
        ].join();
    "#);
    assert_eq!(
        result,
        "smooth,slow,true,true,true,no,smooth,no,media-source,true"
    );
    assert!(heard.is_empty());

    let (result, _) = run(r#"
        const ask = (configuration) => name(navigator.mediaCapabilities.decodingInfo(configuration));
        const video = { contentType: "video/webm; codecs=vp8", width: 1, height: 1, bitrate: 1,
            framerate: 1 };
        const film = "video/webm; codecs=vp8";
        return [
            await ask({ type: "file" }),
            await ask({ type: "file", video: { ...video, contentType: "video" } }),
            await ask({ type: "file", video: { ...video, contentType: "audio/webm" } }),
            await ask({ type: "file", video: { ...video, framerate: 0 } }),
            await ask({ type: "tape", video }),
            await ask({ type: "file", video }),
            await name(navigator.mediaCapabilities.encodingInfo({ type: "record", video })),
        ].join();
    "#);
    assert_eq!(
        result,
        "TypeError,TypeError,TypeError,TypeError,TypeError,worked,worked"
    );

    // Asking is not yet having such a film. The browser hears of it once.
    let (result, heard) = hear(r#"
        const ask = (system, all) => name(navigator.requestMediaKeySystemAccess(system, all));
        const all = [{ initDataTypes: ["cenc"],
            videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }] }];
        return [
            await ask("com.widevine.alpha", all),
            await ask("com.microsoft.playready", all),
            await ask("org.w3.clearkey", all),
            await ask("", all),
            await ask("com.widevine.alpha", []),
            typeof MediaKeys,
        ].join();
    "#);
    let refused = "NotSupportedError,NotSupportedError,NotSupportedError";
    assert_eq!(result, format!("{refused},TypeError,TypeError,function"));
    assert_eq!(heard, [false]);

    let film = r#"
        const video = document.createElement("video");
        const encrypted = event(video, "encrypted");
        const failed = event(video, "error");
        video.src = "/protected.mp4";
        const { initDataType, initData } = await encrypted;
        await failed;
        return [initDataType, initData, video.error.code].join();
    "#;
    let has_h264 = run("return document.createElement('video')\
        .canPlayType('video/mp4; codecs=\"avc1.42E01E\"')");
    if has_h264.0.is_empty() {
        println!("no H.264 here");
        return;
    }
    let (result, heard) = hear(film);
    assert_eq!((result.as_str(), heard), (",,4", vec![true]));

    let (result, heard) = hear(r#"
        const video = document.createElement("video");
        const source = new MediaSource();
        video.src = URL.createObjectURL(source);
        await event(source, "sourceopen");
        const buffer = source.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
        let heard = 0;
        video.addEventListener("encrypted", () => heard++);
        const encrypted = event(video, "encrypted");
        buffer.appendBuffer(await (await fetch("/protected.mp4")).arrayBuffer());
        const { initDataType, initData } = await encrypted;
        await event(video, "error");
        return [initDataType, String.fromCharCode(...new Uint8Array(initData).slice(4)), heard].join();
    "#);
    assert_eq!((result.as_str(), heard), ("cenc,psshkey,1", vec![true]));

    // Others are not touched by this.
    let (result, heard) = run(r#"
        const video = document.createElement("video");
        video.src = "/film.mp4";
        await event(video, "loadeddata");
        return video.videoWidth > 0;
    "#);
    assert_eq!((result.as_str(), heard), ("true", vec![]));
}
