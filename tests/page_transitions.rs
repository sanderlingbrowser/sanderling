//! Checks view transitions between two pages of a site: the picture of the old page is there on the
//! new one, both hear of it, and the new page is as it should be afterwards.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::engine;
use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const SIZE: u32 = 300;
const LIMIT: Duration = Duration::from_secs(30);

/// The box of the first page is red.
const FIRST: &str = r#"<!DOCTYPE html><style>
    @view-transition { navigation: auto }
    body { margin: 0; background: white }
    div { width: 200px; height: 200px; background: rgb(255, 0, 0); view-transition-name: box }
    </style><div></div><script>
    onpageswap = event => sessionStorage.swap = JSON.stringify([
        !!event.viewTransition, event.activation?.navigationType,
        event.activation && new URL(event.activation.entry.url).pathname,
    ]);
    onload = () => requestAnimationFrame(() => requestAnimationFrame(() => {
        location.href = "/second";
    }));
    </script>"#;

/// The box is blue here. The transition stands still and shows the old picture until the address
/// changes.
const SECOND: &str = r#"<!DOCTYPE html><style>
    @view-transition { navigation: auto; types: forwards }
    body { margin: 0; background: white }
    div { width: 200px; height: 200px; background: rgb(0, 0, 255); view-transition-name: box }
    ::view-transition-group(*) { animation-play-state: paused }
    ::view-transition-old(box) { animation: none; opacity: 1 }
    ::view-transition-new(box) { animation: none; opacity: 0 }
    </style><script>
    onpagereveal = async ({ viewTransition }) => {
        const said = [!!viewTransition, [...viewTransition?.types ?? []], !!document.body];
        onhashchange = () => viewTransition?.skipTransition();
        await viewTransition?.ready;
        document.title = sessionStorage.swap + JSON.stringify(said);
        await viewTransition?.finished;
        document.title = "over";
    };
    onpageswap = event => sessionStorage.swap = JSON.stringify([!!event.viewTransition]);
    </script><div></div>"#;

/// Has no rule for transitions.
const PLAIN: &str = r#"<!DOCTYPE html><script>
    onpagereveal = event => document.title =
        sessionStorage.swap + JSON.stringify([event.viewTransition, event.isTrusted]);
    </script><p>A page"#;

/// Two pages that are told when one goes back to them. The transition stands still.
const BLUE: &str = r#"<!DOCTYPE html><style>
    @view-transition { navigation: auto }
    body { margin: 0; background: white }
    div { width: 200px; height: 200px; background: rgb(0, 0, 255); view-transition-name: box }
    ::view-transition-group(*) { animation-play-state: paused }
    ::view-transition-old(box) { animation: none; opacity: 1 }
    ::view-transition-new(box) { animation: none; opacity: 0 }
    </style><title></title><div></div><script>
    onpagereveal = async event => {
        window.transition = event.viewTransition ?? window.transition;
        await event.viewTransition?.ready;
        document.title ||= "blue";
    };
    onpageshow = event => {
        if (event.persisted) {
            document.title = "blue again";
            document.querySelector("div").style.background = "green";
        }
    };
    </script>"#;

/// 1,000 parts of 590 by 590 pixels, nearly all below the window. Pictures of them take 1.3 GiB.
const MANY: &str = r#"<!DOCTYPE html><style>
    body { margin: 0 }
    div { width: 590px; height: 590px; background: rgb(0, 0, 255) }
    ::view-transition-group(*) { animation-play-state: paused }
    ::view-transition-new(*) { animation: none; opacity: 0 }
    ::view-transition-old(*) { animation: none; opacity: 1 }
    </style><body><script>
    for (let i = 0; i < 1000; i++) {
        const part = document.createElement("div");
        part.style.viewTransitionName = "part" + i;
        document.body.append(part);
    }
    onload = async () => {
        const transition = document.startViewTransition(() => {
            for (const part of document.body.children) {
                part.style.background = "red";
            }
        });
        await transition.ready;
        document.title = "many";
    };
    </script>"#;

fn answer(stream: TcpStream) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    let _ = reader.read_line(&mut first);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
    }
    let red = BLUE.replace("blue", "red").replace("0, 0, 255", "255, 0, 0");
    let body = match first.split(' ').nth(1).unwrap_or_default() {
        "/first" => FIRST,
        "/second" => SECOND,
        "/plain" => PLAIN,
        "/blue" => BLUE,
        "/red" => &red,
        "/many" => MANY,
        _ => "",
    };
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length:";
    let _ = write!(reader.get_mut(), "{head} {}\r\n\r\n{body}", body.len());
}

struct Page {
    context: Rc<SoftwareRenderingContext>,
}

impl Page {
    /// The colour in the middle of the box.
    fn middle(&self) -> [u8; 3] {
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(SIZE as i32, SIZE as i32),
        );
        let pixels = self.context.read_to_image(area).unwrap().into_raw();
        let start = ((100 * SIZE + 100) * 4) as usize;
        pixels[start..start + 3].try_into().unwrap()
    }
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

fn wait(servo: &Servo, webview: &WebView, what: &str, is_done: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + LIMIT;
    loop {
        let title = webview.page_title().unwrap_or_default();
        if is_done(&title) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {what}, the title is {title:?}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_page_shows_the_picture_of_the_one_before() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(|| answer(stream));
        }
    });

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(engine::preferences(false))
        .build();
    let page = Rc::new(Page {
        context: context.clone(),
    });
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(page.clone())
        .url(Url::parse(&format!("{site}/first")).unwrap())
        .build();

    let wanted = r#"[true,"push","/second"][true,["forwards"],true]"#;
    wait(&servo, &webview, wanted, |title| title == wanted);
    wait(&servo, &webview, "the old picture", |_| page.middle() == [255, 0, 0]);

    webview.load(Url::parse(&format!("{site}/second#end")).unwrap());
    wait(&servo, &webview, "the end", |title| title == "over");
    wait(&servo, &webview, "the new page", |_| page.middle() == [0, 0, 255]);

    // An address that is typed in gets no transition.
    webview.load(Url::parse(&format!("{site}/plain")).unwrap());
    let wanted = "[false][null,true]";
    wait(&servo, &webview, wanted, |title| title == wanted);

    // Pages that one goes back to are kept with what they have painted last, but the pictures in it
    // are gone. Green tells that they have painted anew.
    let shows = |what: &str, color: [u8; 3]| {
        let start = Instant::now();
        while page.middle() != color {
            assert!(start.elapsed() < LIMIT, "{what} shows {:?}", page.middle());
            servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    };
    webview.load(Url::parse(&format!("{site}/red")).unwrap());
    wait(&servo, &webview, "the red page", |title| title == "red");
    shows("the red page", [255, 0, 0]);
    for round in 0..6 {
        webview.evaluate_javascript("location.href = '/blue'", |_| {});
        let red = if round == 0 { [255, 0, 0] } else { [0, 128, 0] };
        wait(&servo, &webview, "the next page", |title| title == "blue");
        shows("the old picture", red);
        if round % 2 == 0 {
            webview.evaluate_javascript("transition.skipTransition()", |_| {});
            shows("the blue page", [0, 0, 255]);
        }
        webview.go_back(1);
        wait(&servo, &webview, "the red page again", |title| title == "red again");
        shows(&format!("the red page again, {round},"), [0, 128, 0]);
        webview.go_forward(1);
        wait(&servo, &webview, "the blue page again", |title| title == "blue again");
        shows(&format!("the blue page again, {round},"), [0, 128, 0]);
        webview.go_back(1);
        wait(&servo, &webview, "the red page again", |title| title == "red again");
        shows(&format!("the red page again, {round},"), [0, 128, 0]);
    }

    // Not every system tells.
    let Some(before) = servo_allocator::process_memory() else {
        return;
    };
    webview.load(Url::parse(&format!("{site}/many")).unwrap());
    wait(&servo, &webview, "the page with many parts", |title| title == "many");
    shows("the page with many parts", [0, 0, 255]);
    let after = servo_allocator::process_memory().unwrap();
    let grown = after.saturating_sub(before) >> 20;
    println!("the pictures took {grown} MiB");
    assert!(grown < 900, "the pictures took {grown} MiB");
}
