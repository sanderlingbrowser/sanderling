//! `chrome.tabCapture`: an extension has the sound of a tab, after the user has clicked on it there.
//! Needs no device for sound.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::extensions::{Extension, Extensions, Tabs};
use sanderling_media::capture::{self, Shot, Surface};
use serde_json::json;
use servo::{
    DevicePoint, InputEvent, JSValue, MouseButton, MouseButtonAction, MouseButtonEvent, LoadStatus, Opts, Preferences, Servo, ServoBuilder, SoftwareRenderingContext,
    StringRequest, UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// A tone, after a click.
const SITE: &str = r#"<!DOCTYPE html><body style="height: 300px"><script>
    addEventListener("mousedown", () => {
        window.context = new AudioContext();
        const tone = new OscillatorNode(context, { frequency: 1000 });
        tone.connect(context.destination);
        tone.start();
    });
</script>"#;

const SCRIPT: &str = r#"
    const heard = [];
    chrome.tabCapture.onStatusChanged.addListener(({ status }) => heard.push(status));
    const failure = (promise) => promise.then((it) => `worked: ${it}`, (error) => error.message);
    const wanted = (chromeMediaSourceId) =>
        ({ audio: { mandatory: { chromeMediaSource: "tab", chromeMediaSourceId } } });
    const streamOf = (id) => navigator.mediaDevices.getUserMedia(wanted(id));
    // The loudest frequency of a stream, in Hz, and how loud it is from 0 to 1.
    // After a delay, sound plays one percent faster until it has caught up: 3030 Hz in place of 3000.
    const listen = async (stream) => {
        const context = new AudioContext();
        const analyser = new AnalyserNode(context, { fftSize: 4096, smoothingTimeConstant: 0 });
        context.createMediaStreamSource(stream).connect(analyser);
        analyser.connect(context.destination);
        await context.resume();
        await new Promise((done) => setTimeout(done, 700));
        const all = new Float32Array(analyser.frequencyBinCount);
        analyser.getFloatFrequencyData(all);
        const samples = new Float32Array(2048);
        analyser.getFloatTimeDomainData(samples);
        const most = Math.max(...samples.map(Math.abs));
        await context.close();
        const at = all.indexOf(Math.max(...all));
        return [Math.round((at * context.sampleRate) / 4096 / 100) * 100, most.toFixed(1)].join();
    };
    const colorOf = (video, x) => {
        const canvas = new OffscreenCanvas(video.videoWidth, video.videoHeight).getContext("2d");
        canvas.drawImage(video, 0, 0);
        // Films keep colours only nearly.
        return [...canvas.getImageData(x, 20, 1, 1).data.slice(0, 3)].map((it) => it < 8 ? 0 : it > 247 ? 255 : it);
    };
    const play = async (video) => {
        video.muted = true;
        document.body.append(video);
        const shown = new Promise((done, fail) => {
            video.onplaying = done;
            video.onerror = () => fail(new Error(video.error.message));
        });
        await video.play();
        await shown;
        await new Promise((done) => setTimeout(done, 200));
        return `${video.videoWidth}x${video.videoHeight}`;
    };
    const pictureOf = async (name, sound) => {
        const wants = (name) => ({ mandatory: { chromeMediaSource: "tab", chromeMediaSourceId: name } });
        const stream = await navigator.mediaDevices.getUserMedia({ video: wants(name), audio: sound ? wants(sound) : false });
        window.stream = stream;
        const video = document.createElement("video");
        video.srcObject = stream;
        const size = await play(video);
        const { displaySurface } = stream.getVideoTracks()[0].getSettings();
        const result = [stream.getTracks().map((it) => it.kind), displaySurface, size, colorOf(video, 5)];
        video.pause();
        video.srcObject = null;
        return result.join(";");
    };
    // Apple's systems have no decoder for the pictures of recordings.
    const canPlay = () => document.createElement("video").canPlayType('video/webm; codecs="vp8"') !== "";
    const record = async (stream) => {
        const recorder = new MediaRecorder(stream);
        const events = [];
        let data;
        recorder.ondataavailable = (event) => data = event.data;
        for (const name of ["start", "dataavailable", "stop", "error"]) {
            recorder.addEventListener(name, () => events.push(name));
        }
        recorder.start();
        await new Promise((done) => setTimeout(done, 1200));
        const stopped = new Promise((done) => recorder.onstop = done);
        recorder.stop();
        await stopped;
        const video = document.createElement("video");
        const about = [events, recorder.mimeType, recorder.state, data.size > 300];
        if (!canPlay()) {
            // The first picture says its size after these three bytes.
            const bytes = new Uint8Array(await data.arrayBuffer());
            const at = bytes.findIndex((it, at) => it === 0x9d && bytes[at + 1] === 1 && bytes[at + 2] === 0x2a);
            const size = [3, 5].map((next) => bytes[at + next] | (bytes[at + next + 1] & 0x3f) << 8);
            return [...about, at > 0 && size.join("x"), "not played"].join(";");
        }
        video.src = URL.createObjectURL(data);
        let size = await play(video);
        const [red, green, blue] = colorOf(video, 40);
        return [...about, size, red > 200 && green < 50 && blue < 50 ? "red" : [red, green, blue]].join(";");
    };
"#;

/// Gives the address of a site. 
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                let body = if request.starts_with("GET / ") { SITE } else { "" };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

struct Page {
    extensions: Rc<Extensions>,
    loaded: RefCell<HashMap<WebViewId, bool>>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        self.extensions.tab_load_status(&webview, status);
        let is_loaded = status == LoadStatus::Complete;
        self.loaded.borrow_mut().insert(webview.id(), is_loaded);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        self.extensions.handle(&webview, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.extensions.document_closed(document);
    }
}

struct OpenTabs {
    all: RefCell<Vec<WebView>>,
    open: Box<dyn Fn(Url) -> WebView>,
    extensions: Rc<Extensions>,
}

impl Tabs for OpenTabs {
    fn all(&self) -> Vec<WebView> {
        self.all.borrow().clone()
    }

    fn active(&self) -> Option<WebViewId> {
        Some(self.all.borrow().last()?.id())
    }

    fn open(&self, url: Url, _: bool) -> Result<WebView, String> {
        let tab = (self.open)(url);
        self.all.borrow_mut().push(tab.clone());
        Ok(tab)
    }

    fn activate(&self, tab: WebViewId) -> Result<(), String> {
        let mut all = self.all.borrow_mut();
        let index = all.iter().position(|it| it.id() == tab).unwrap();
        let tab = all.remove(index);
        all.push(tab);
        Ok(())
    }

    fn close(&self, tab: WebViewId) -> Result<(), String> {
        self.extensions.tab_closed(tab);
        self.all.borrow_mut().retain(|it| it.id() != tab);
        Ok(())
    }

    fn search(&self, words: &str) -> Option<Url> {
        let site = self.all.borrow()[0].url()?.join("/").ok()?;
        site.join(&format!("search/{words}")).ok()
    }

    fn open_popup(&self, _: &str) -> Result<(), String> {
        Err("not in this test".into())
    }
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
}

impl Browser {
    #[track_caller]
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        self.page.extensions.tick();
        thread::sleep(Duration::from_millis(1));
    }

    #[track_caller]
    fn open(&self, tab: &WebView, url: &str) {
        self.page.loaded.borrow_mut().insert(tab.id(), false);
        tab.load(Url::parse(url).unwrap());
        self.wait_until(url, || self.page.loaded.borrow()[&tab.id()]);
    }

    #[track_caller]
    fn evaluate(&self, tab: &WebView, script: &str) -> JSValue {
        let result = Rc::new(Cell::new(None));
        let result_in_callback = result.clone();
        tab.evaluate_javascript(script, move |value| result_in_callback.set(Some(value)));
        let taken = RefCell::new(None);
        self.wait_until(script, || {
            let value = result.take();
            let is_there = value.is_some();
            taken.replace(value);
            is_there
        });
        let value = taken.into_inner().unwrap();
        value.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    fn start(&self, tab: &WebView, promise: &str) {
        self.evaluate(
            tab,
            &format!(
                "window.answer = undefined;
                 (async () => String(await ({promise})))()
                     .catch((error) => `failed: ${{error?.message}}`)
                     .then((text) => window.answer = text); 0"
            ),
        );
    }

    #[track_caller]
    fn answer(&self, tab: &WebView) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.evaluate(tab, "window.answer") {
                JSValue::String(text) => return text,
                _ => assert!(Instant::now() < deadline, "no answer"),
            }
        }
    }

    /// What becomes of a promise in the page.
    #[track_caller]
    fn text(&self, tab: &WebView, promise: &str) -> String {
        self.start(tab, promise);
        self.answer(tab)
    }
}

#[test]
fn an_extension_has_the_sound_of_a_tab() {
    // As in the browser, pages are in another process.
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    sanderling_crypto::provider().install_default().unwrap();
    let storage = std::env::temp_dir().join(format!("sanderling-capture-{}", std::process::id()));
    let site = serve();
    let folder = storage.join("extension");
    fs::create_dir_all(&folder).unwrap();
    let manifest = json!({
        "manifest_version": 3, "name": "Test", "version": "1.0", "action": {},
        "background": { "service_worker": "background.js" },
        "permissions": ["tabCapture", "desktopCapture"],
    });
    let script = SCRIPT;
    for (name, text) in [
        ("manifest.json", manifest.to_string().as_str()),
        ("page.html", "<!DOCTYPE html><script src=page.js></script>"),
        ("page.js", script),
        ("background.js", "chrome.action.onClicked.addListener(() => {});"),
    ] {
        fs::write(folder.join(name), text).unwrap();
    }
    let extension = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(extension.missing_parts(), "");
    let id = extension.id.clone();
    let extensions = Rc::new(Extensions::new(storage.join("data"), "en-US".into()));
    extensions.add(extension).unwrap();

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 300)).unwrap());
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            dom_webrtc_enabled: true,
            ..Preferences::default()
        })
        .protocol_registry(extensions.protocols())
        .build();
    let content = Rc::new(UserContentManager::new(&servo));
    extensions.install(&content).unwrap();
    let page = Rc::new(Page {
        extensions: extensions.clone(),
        loaded: RefCell::default(),
    });
    let open = {
        let (servo, context) = (servo.clone(), context.clone());
        let (content, page) = (content.clone(), page.clone());
        move |url| {
            let tab = WebViewBuilder::new(&servo, context.clone())
                .user_content_manager(content.clone())
                .delegate(page.clone())
                .url(url)
                .build();
            tab.show();
            tab
        }
    };
    let web = open(Url::parse(&site).unwrap());
    let own = open(Url::parse("about:blank").unwrap());
    let tabs = Rc::new(OpenTabs {
        all: RefCell::new(vec![web.clone(), own.clone()]),
        open: Box::new(open),
        extensions: extensions.clone(),
    });
    extensions.start(&servo, context, content, tabs.clone());
    let browser = Browser {
        servo,
        page: page.clone(),
    };
    browser.wait_until("first pages", || {
        let loaded = page.loaded.borrow();
        [&own, &web]
            .iter()
            .all(|tab| loaded.get(&tab.id()) == Some(&true))
    });
    browser.open(&own, &format!("chrome-extension://{id}/page.html"));
    click(&web);
    browser.wait_until("the tone", || {
        browser.evaluate(&web, "window.context?.state") == JSValue::String("running".into())
    });

    // Not before the user has clicked on it there.
    tabs.activate(web.id()).unwrap();
    let ask = "chrome.tabCapture.getMediaStreamId({})";
    let failed = browser.text(&own, &format!("failure({ask})"));
    assert!(failed.starts_with("Extension has not been invoked"), "{failed}");
    let guess = "failure(streamOf('0123456789abcdef0123456789abcdef'))";
    assert_eq!(browser.text(&own, guess), "Error starting tab capture");
    let microphone = "failure(navigator.mediaDevices.getUserMedia({ audio: true }))";
    assert_eq!(browser.text(&own, microphone), "Permission denied");

    extensions.click(&id);
    let stream = format!("{ask}.then(streamOf).then((it) => (window.stream = it).getTracks().map(
        (track) => [track.kind, track.readyState, track.label].join()))");
    assert_eq!(browser.text(&own, &stream), "audio,live,Tab audio");
    let captured = "chrome.tabCapture.getCapturedTabs().then((all) => all.map((it) => it.status))";
    assert_eq!(browser.text(&own, captured), "active");
    assert_eq!(browser.text(&own, "listen(stream)"), "1000,1.0");
    let again = browser.text(&own, &format!("failure({ask})"));
    assert_eq!(again, "Cannot capture a tab with an active stream.");
    assert_eq!(browser.text(&own, "heard.join()"), "active");
    let off = "(stream.getTracks()[0].enabled = false, listen(stream)).then((it) => it.split(',')[1])";
    assert_eq!(browser.text(&own, off), "0.0");

    // The picture, which the browser gives to `capture`, in a video and in a recording.
    assert!(!capture::is_seen(web.id()));
    let stop = "stream.getTracks()[0].stop()";
    browser.text(&own, stop);
    browser.wait_until("the end", || browser.text(&own, captured).is_empty());
    browser.start(&own, &format!("{ask}.then((name) => pictureOf(name, name))"));
    browser.wait_until("the view", || capture::is_seen(web.id()));
    let red = || Shot { width: 64, height: 48, data: [0, 0, 255, 255].repeat(64 * 48).into() };
    capture::show(web.id(), red());
    assert_eq!(browser.answer(&own), "audio,video;browser;64x48;255,0,0");
    let color = match browser.text(&own, "canPlay()").as_str() {
        "true" => "red",
        _ => "not played",
    };
    let recorded = "record(stream)";
    assert_eq!(browser.text(&own, recorded),
        format!("start,dataavailable,stop;video/webm;codecs=vp8,opus;inactive;true;64x48;{color}"));
    let kinds = "['', 'video/webm', 'video/webm;codecs=vp8,opus', 'audio/webm', 'video/mp4'].map(
        (type) => MediaRecorder.isTypeSupported(type))";
    assert_eq!(browser.text(&own, kinds), "true,true,true,true,false");
    let other = "failure(new Promise(() => new MediaRecorder(stream, { mimeType: 'video/mp4' })))";
    assert_eq!(browser.text(&own, other), "Cannot record video/mp4");
    browser.text(&own, "stream.getTracks().forEach((track) => track.stop())");
    browser.wait_until("the end", || !capture::is_seen(web.id()));

    // What is drawn can be recorded too.
    let drawn = "(() => {
        const canvas = document.createElement('canvas');
        canvas.width = canvas.height = 64;
        const context = canvas.getContext('2d');
        context.fillStyle = 'red';
        context.fillRect(0, 0, 64, 64);
        return record(canvas.captureStream(30));
    })()";
    assert_eq!(browser.text(&own, drawn),
        format!("start,dataavailable,stop;video/webm;codecs=vp8;inactive;true;64x64;{color}"));

    // Recorders keep their films in files of their own.
    let kept = "(async () => {
        const wait = (work) => new Promise((done, failed) => work(done, failed));
        const { root } = await wait((done, failed) => webkitRequestFileSystem(PERSISTENT, 1e6, done, failed));
        const file = await wait((done, failed) => root.getFile('a film.webm', { create: true }, done, failed));
        const writer = await wait((done, failed) => file.createWriter(done, failed));
        const write = (work) => wait((done) => { writer.onwriteend = done; work(); });
        await write(() => writer.write(new Blob(['0123', '4567'])));
        await write(() => writer.write(new Blob(['89'])));
        writer.seek(2);
        await write(() => writer.write(new Blob(['ab'])));
        const read = await wait((done, failed) => file.file(done, failed));
        const part = await fetch(file.toURL(), { headers: { Range: 'bytes=3-4' } });
        const all = await wait((done, failed) => root.createReader().readEntries(done, failed));
        const again = await wait((done, failed) => webkitResolveLocalFileSystemURL(file.toURL(), done, failed));
        const missing = await wait((done) => root.getFile('none', {}, done, done));
        window.kept = file.toURL();
        return [await read.text(), read.type, writer.length, part.status, await part.text(),
            all.length, again.fullPath, missing.name, kept.replace(/[a-p]{32}/, 'id')].join();
    })()";
    assert_eq!(browser.text(&own, kept), "01ab456789,video/webm,10,206,b4,1,/a film.webm,NotFoundError,\
        filesystem:chrome-extension://id/persistent/a%20film.webm");
    let address = browser.text(&own, "kept");
    let other = format!("fetch('{address}').then(() => 'read', () => 'refused')");
    assert_eq!(browser.text(&web, &other), "refused");
    assert_eq!(browser.text(&web, "typeof webkitRequestFileSystem"), "undefined");

    // The user chooses, each time.
    let choose = "new Promise((done) => chrome.desktopCapture.chooseDesktopMedia(
        ['tab', 'screen', 'audio'], (id, { canRequestAudioTrack }) => done([id.length, canRequestAudioTrack, window.chosen = id])))
        .then((it) => it.slice(0, 2))";
    browser.start(&own, choose);
    browser.wait_until("the question", || extensions.capture_question().is_some());
    let (question, name) = extensions.capture_question().unwrap();
    assert_eq!(name, "Test");
    assert!(extensions.questions().is_empty());
    let choices = extensions.capture_choices(question);
    assert!(choices.iter().all(|choice| choice.surface() != Surface::Window));
    let first = choices.into_iter().next().unwrap();
    assert_eq!(first.surface(), Surface::Tab);
    extensions.answer_capture(question, Some(first));
    assert_eq!(browser.answer(&own), "32,true");
    browser.start(&own, "pictureOf(chosen)");
    browser.wait_until("the view", || capture::is_seen(web.id()));
    capture::show(web.id(), red());
    assert_eq!(browser.answer(&own), "video;browser;64x48;255,0,0");
    browser.text(&own, "stream.getTracks()[0].stop()");
    browser.start(&own, "failure(navigator.mediaDevices.getDisplayMedia({ video: true }))");
    browser.wait_until("the question", || extensions.capture_question().is_some());
    let (question, _) = extensions.capture_question().unwrap();
    extensions.answer_capture(question, None);
    assert_eq!(browser.answer(&own), "Permission denied");

    // Screens have no sound: who asks for both gets the picture.
    struct Still(fn() -> Shot);
    impl capture::Grab for Still {
        fn grab(&mut self) -> Result<Option<Shot>, capture::Gone> {
            Ok(Some((self.0)()))
        }
    }
    let screen = capture::Outside {
        surface: Surface::Screen,
        name: "Screen".into(),
        open: Box::new(move |_| Some(Box::new(Still(red)))),
    };
    let origin = browser.text(&own, "location.origin");
    let name = capture::grant(capture::Source::Outside(Arc::new(screen)), origin);
    let both = format!("(() => {{
        const mandatory = {{ chromeMediaSource: 'desktop', chromeMediaSourceId: '{name}' }};
        return navigator.mediaDevices.getUserMedia({{ audio: {{ mandatory }}, video: {{ mandatory }} }})
            .then((it) => it.getTracks().map((track) => (track.stop(), track.kind)));
    }})()");
    assert_eq!(browser.text(&own, &both), "video");
    let cancel = "new Promise((done) => {
        const { chooseDesktopMedia, cancelChooseDesktopMedia } = chrome.desktopCapture;
        const id = chooseDesktopMedia(['screen'], (name) => done([typeof id, name]));
        setTimeout(() => cancelChooseDesktopMedia(id), 50);
    })";
    assert_eq!(browser.text(&own, cancel), "number,");
    assert!(extensions.capture_question().is_none());
    browser.wait_until("the end", || !capture::is_seen(web.id()));

    // It ends when the page stops it, or with the tab.
    assert_eq!(browser.text(&own, &format!("{ask}.then(streamOf).then((it) => (window.stream = it).active)")), "true");
    browser.text(&own, "heard.splice(1)");
    let stop = "(stream.getTracks()[0].stop(), [stream.active, stream.getTracks()[0].readyState])";
    assert_eq!(browser.text(&own, stop), "false,ended");
    browser.wait_until("the event", || browser.text(&own, "heard.join()") == "active,stopped");
    browser.wait_until("the end", || browser.text(&own, captured).is_empty());
    let capture = "new Promise((done) => chrome.tabCapture.capture({ audio: true }, (it) => {
        it.getAudioTracks()[0].onended = () => window.ended = it.active;
        done(it.id.length);
    }))";
    assert_eq!(browser.text(&own, capture), "36");
    assert_eq!(browser.text(&own, "window.ended"), "undefined");

    // What an `AudioContext` makes for a stream can be heard by another.
    let made = "(() => {
        const context = window.first = new AudioContext();
        const tone = new OscillatorNode(context, { frequency: 3000 });
        const end = context.createMediaStreamDestination();
        tone.connect(end);
        tone.start();
        return context.resume().then(() => listen(end.stream));
    })()";
    assert_eq!(browser.text(&own, made), "3000,1.0");

    // And it can be changed by a script.
    let changed = "(() => {
        const context = window.second = new AudioContext();
        const tone = new OscillatorNode(context, { frequency: 2000 });
        const quiet = new GainNode(context, { gain: 0.1 });
        const script = context.createScriptProcessor(1024, 1, 1);
        script.onaudioprocess = ({ inputBuffer, outputBuffer }) => outputBuffer.copyToChannel(
            inputBuffer.getChannelData(0).map((sample) => sample * 5), 0);
        const end = context.createMediaStreamDestination();
        tone.connect(quiet).connect(script).connect(end);
        tone.start();
        return context.resume().then(() => listen(end.stream));
    })()";
    assert_eq!(browser.text(&own, changed), "2000,0.5");

    tabs.close(web.id()).unwrap();
    drop(web);
    let ended = JSValue::Boolean(false);
    browser.wait_until("the end of the track", || browser.evaluate(&own, "window.ended") == ended);
    let _ = fs::remove_dir_all(&storage);
}

fn click(tab: &WebView) {
    for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
        let point = DevicePoint::new(100.0, 100.0).into();
        let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
        tab.notify_input_event(InputEvent::MouseButton(event));
    }
}
