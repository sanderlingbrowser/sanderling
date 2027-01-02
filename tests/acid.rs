//! Checks the pages Acid2 and Acid3 as they were made (tests/acid, see the licence there), at the
//! scales that displays have, and links that were visited. All in one test, because a process can
//! have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use euclid::Scale;
use image::{Rgba, RgbaImage};
use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, JSValue, LoadStatus, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(60);
/// Windows calls these 100, 111, 125, 150 and 200 %.
const SCALES: [f32; 5] = [1.0, 1.1111112, 1.25, 1.5, 2.0];
const RED: [u8; 3] = [255, 0, 0];
const LIME: [u8; 3] = [0, 255, 0];

/// Rows that are red under their boxes: grids, flex boxes and boxes placed by percentages,
/// of many widths.
const TOUCHING: &str = r#"<!DOCTYPE html><style>
body { margin: 8px }
div { position: relative; height: 5px; background: #f00 }
.grid { display: grid; grid-template-columns: repeat(25, 1fr) }
.flex { display: flex }
.flex i { flex: 1 }
i { background: #0a7 }
.thirds i, .sevenths i { position: absolute; top: 0; bottom: 0 }
</style><script>
const placed = (count) => Array.from({ length: count }, (_, place) =>
    `<i style="left: ${100 / count * place}%; ${place + 1 < count ? `width: ${100 / count}%` : "right: 0"}"></i>`).join("");
const kinds = {
    grid: "<i></i>".repeat(25), flex: "<i></i>".repeat(11), thirds: placed(3), sevenths: placed(7),
};
for (let row = 0; row < 100; row++) {
    const kind = Object.keys(kinds)[row % 4];
    document.write(`<div class=${kind} style="width: ${300 + row * 2.3}px">${kinds[kind]}</div>`);
}
</script>"#;

/// Boxes of 50 pixels: a page that was seen, one that was not, one from another site, and a frame
/// from another site with a link to a page that was seen there.
const LINKS: &str = "<!DOCTYPE html><style>
    body { margin: 0; font-size: 0 }
    a, iframe { display: inline-block; width: 50px; height: 50px; border: 0 }
    a:link { background: lime; outline-width: 1px }
    a:visited { background: red; outline-width: 9px }
    </style><a id=seen href=/seen></a><a id=unseen href=/unseen target=place></a><a
    id=other href=http://localhost:PORT/seen></a><iframe src=http://localhost:PORT/framed></iframe>
    <iframe name=place style='visibility: hidden'></iframe>";

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

struct Browser {
    servo: Servo,
    port: u16,
}

struct Tab<'a> {
    servo: &'a Servo,
    webview: WebView,
    page: Rc<Page>,
    context: Rc<SoftwareRenderingContext>,
    scale: f32,
}

impl Browser {
    fn address(&self, path: &str) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}/{path}", self.port)).unwrap()
    }

    fn open(&self, url: Url, scale: f32) -> Tab<'_> {
        let size = PhysicalSize::new((800.0 * scale) as u32, (600.0 * scale) as u32);
        let context = Rc::new(SoftwareRenderingContext::new(size).unwrap());
        context.make_current().unwrap();
        let page = Rc::new(Page::default());
        let webview = WebViewBuilder::new(&self.servo, context.clone())
            .delegate(page.clone())
            .hidpi_scale_factor(Scale::new(scale))
            .url(url)
            .build();
        let tab = Tab {
            servo: &self.servo,
            webview,
            page,
            context,
            scale,
        };
        tab.wait_until("load", || tab.page.is_loaded.get());
        tab
    }
}

impl Tab<'_> {
    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn load(&self, url: Url) {
        self.page.is_loaded.set(false);
        self.webview.load(url);
        self.wait_until("load", || self.page.is_loaded.get());
    }

    fn text(&self, script: &str) -> String {
        let result = Rc::new(RefCell::new(None));
        let sink = result.clone();
        self.webview
            .evaluate_javascript(script, move |value| *sink.borrow_mut() = Some(value));
        self.wait_until(script, || result.borrow().is_some());
        match result.take().unwrap() {
            Ok(JSValue::String(text)) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn image(&self) -> RgbaImage {
        let size = self.context.size();
        self.context
            .read_to_image(DeviceIntRect::from_origin_and_size(
                DeviceIntPoint::zero(),
                DeviceIntSize::new(size.width as i32, size.height as i32),
            ))
            .unwrap()
    }

    /// The picture, once it shows something and stays the same for a while. The first one can take
    /// long when the graphics driver has yet to compile its programs.
    fn settled(&self) -> RgbaImage {
        let deadline = Instant::now() + TIMEOUT;
        let mut image = self.image();
        loop {
            let until = Instant::now() + Duration::from_millis(300);
            while Instant::now() < until {
                self.turn();
            }
            let next = self.image();
            let is_empty = next.pixels().all(|pixel| pixel == next.get_pixel(0, 0));
            if next == image && !is_empty {
                return image;
            }
            assert!(Instant::now() < deadline, "the page stays empty or goes on changing");
            image = next;
        }
    }

    /// The color at a place in CSS pixels.
    fn color(&self, image: &RgbaImage, x: f32, y: f32) -> [u8; 3] {
        let at = |place: f32| (place * self.scale) as u32;
        rgb(image.get_pixel(at(x), at(y)))
    }

    fn wait_for_color(&self, what: &str, x: f32, expected: [u8; 3]) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let color = self.color(&self.image(), x, 25.0);
            if color == expected {
                return;
            }
            assert!(Instant::now() < deadline, "{what} is {color:?}");
            self.turn();
        }
    }
}

fn rgb(pixel: &Rgba<u8>) -> [u8; 3] {
    [pixel[0], pixel[1], pixel[2]]
}

/// Whether it is red or pink. Yellow and gray are not.
fn is_reddish(color: [u8; 3]) -> bool {
    let [red, green, _] = color.map(i32::from);
    red > green + 40
}

fn check_acid2(browser: &Browser) {
    let reference = browser.open(browser.address("acid2/reference.html"), 1.0);
    let expected = reference.settled();
    for scale in SCALES {
        let tab = browser.open(browser.address("acid2/index.html#top"), scale);
        // The text above is as high as the font makes it. So the face can begin anywhere between two
        // pixels.
        for lower in [0.0, 0.2, 0.4, 0.6, 0.8] {
            tab.text(&format!(
                "document.querySelector('.intro').style.paddingBottom = 'calc(.5em + {lower}px)';
                document.getElementById('top').scrollIntoView(), ''"
            ));
            let image = tab.settled();
            if scale == 1.0 && lower == 0.0 {
                // The nose has slanted edges, which are smoothed here and not in the reference.
                let is_nose = |x, y| (144..168).contains(&x) && (180..204).contains(&y);
                let wrong: Vec<_> = image
                    .enumerate_pixels()
                    .zip(expected.pixels())
                    .filter(|((x, y, pixel), expected)| {
                        // Two transparent pictures lie over each other at the eyes, and each may be
                        // rounded by one.
                        let differs =
                            |channel: usize| pixel[channel].abs_diff(expected[channel]) > 2;
                        !is_nose(*x, *y) && (0..3).any(differs)
                    })
                    .map(|((x, y, _), _)| (x, y))
                    .collect();
                // The smoothing of the letters above the face may differ on Windows.
                let (letters, face): (Vec<_>, Vec<_>) =
                    wrong.into_iter().partition(|(_, y)| *y <= 100);
                println!("{} pixels of the letters differ", letters.len());
                assert!(
                    face.is_empty(),
                    "{} wrong pixels in Acid2, from {:?} to {:?}",
                    face.len(),
                    face.first(),
                    face.last()
                );
            }
            if let Some((x, y, _)) = image
                .enumerate_pixels()
                // The letters above the face have colored edges.
                .find(|(_, y, pixel)| *y as f32 > 100.0 * scale && is_reddish(rgb(pixel)))
            {
                panic!("Acid2 is red at {x}, {y} at scale {scale}, {lower} lower");
            }
            // The face consists of squares of 12 pixels, but for the eyes and the nose.
            for (row, column) in (0..14).flat_map(|row| (0..14).map(move |column| (row, column))) {
                if (3..5).contains(&row) || ((6..8).contains(&row) && (6..8).contains(&column)) {
                    continue;
                }
                let (x, y) = (
                    72.0 + 12.0 * column as f32 + 6.5,
                    108.0 + 12.0 * row as f32 + 6.5,
                );
                assert_eq!(
                    tab.color(&image, x, y),
                    rgb(expected.get_pixel(x as u32, y as u32)),
                    "Acid2, row {row}, column {column} at scale {scale}, {lower} lower"
                );
            }
        }
    }
}

fn check_acid3(browser: &Browser) {
    for scale in [1.0, 1.1111112, 1.5] {
        let tab = browser.open(browser.address("acid3/index.html"), scale);
        tab.wait_until("Acid3", || {
            tab.text("String(index >= tests.length)") == "true"
        });
        let log = tab.text("log");
        let failures: Vec<_> = log.lines().filter(|line| line.contains("failed")).collect();
        assert_eq!(tab.text("String(score)"), "100", "{failures:?}");

        let image = tab.settled();
        for (x, y, pixel) in image.enumerate_pixels() {
            let (left, top, color) = (x as f32 / scale, y as f32 / scale, rgb(pixel));
            // The red text and the edges of the pink box would be above the red bucket. The letters
            // there have orange and blue edges.
            let is_red = color[0] > 200 && color[1] < 60 && color[2] < 60;
            let is_pink = color[0] > 200 && color[1].saturating_add(15) < color[0].min(color[2]);
            assert!(
                top > 160.0 || !(is_red || is_pink),
                "Acid3 has {color:?} at {left}, {top} at scale {scale}"
            );
            // Nothing may be beside the white box.
            assert!(
                left < 670.0 || color == [192; 3],
                "Acid3 has {color:?} at {left}, {top} at scale {scale}"
            );
        }
    }
}

/// Boxes that touch leave no gap, wherever on the pixels of the display their edges are.
fn check_touching_boxes(browser: &Browser) {
    for scale in [1.0, 1.1, 1.1111112, 1.25, 1.5, 1.75] {
        let tab = browser.open(browser.address("touching"), scale);
        let image = tab.settled();
        assert_eq!(tab.color(&image, 20.0, 8.5), [0, 170, 119]);
        let red: Vec<_> = image
            .enumerate_pixels()
            .filter(|(_, _, pixel)| is_reddish(rgb(pixel)))
            .map(|(x, y, _)| (x, y))
            .collect();
        assert!(
            red.is_empty(),
            "{} red pixels at scale {scale}, first {:?}",
            red.len(),
            red.first()
        );
    }
}

fn check_visited(browser: &Browser) {
    let there = |path: &str| {
        let mut url = browser.address(path);
        url.set_host(Some("localhost")).unwrap();
        url
    };
    let tab = browser.open(there("seen"), 1.0);
    tab.load(browser.address("seen"));
    tab.load(browser.address("links"));
    tab.wait_for_color("a seen page", 25.0, RED);
    tab.wait_for_color("an unseen page", 75.0, LIME);
    tab.wait_for_color("a seen page of another site", 125.0, LIME);
    tab.wait_for_color("a link in a frame of another site", 175.0, LIME);

    let told = "[getComputedStyle(seen).backgroundColor, getComputedStyle(seen).outlineWidth,
        seen.matches(':visited'), seen.matches(':link'), seen.matches(':any-link'),
        document.querySelectorAll(':visited').length].join(' ')";
    assert_eq!(tab.text(told), "rgb(0, 255, 0) 1px false true true 0");

    // It counts from the moment that somebody follows the link.
    tab.text("unseen.click(), ''");
    tab.wait_for_color("a followed link", 75.0, RED);
    // A link changes with its address.
    tab.text("unseen.href = '/never', ''");
    tab.wait_for_color("a link with a new address", 75.0, LIME);
    tab.text("unseen.href = '/seen', ''");
    tab.wait_for_color("a link with a seen address", 75.0, RED);

    // The same frame as a page of its own knows what was seen on its site.
    tab.load(there("framed"));
    tab.wait_for_color("the other site's own link", 25.0, RED);
}

/// Answers from tests/acid, with the types that the original servers had.
fn answer(path: &str, port: u16) -> (&'static str, &'static str, Vec<u8>) {
    let html = "text/html; charset=utf-8";
    let links = LINKS.replace("PORT", &port.to_string());
    match path {
        "/seen" | "/unseen" => return ("200 OK", html, b"<title>page</title>".to_vec()),
        "/touching" => return ("200 OK", html, TOUCHING.as_bytes().to_vec()),
        "/links" => return ("200 OK", html, links.into_bytes()),
        // Without the frames, or it would hold itself.
        "/framed" => {
            let end = links.find("<a id=unseen").unwrap();
            return ("200 OK", html, links[..end].as_bytes().to_vec());
        }
        _ => {}
    }
    // Missing on purpose.
    let missing = path.contains("status(404)") || path.contains("..");
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap()
        .trim_start_matches('/');
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/acid")
        .join(path);
    match std::fs::read(file) {
        Ok(body) if !missing => {
            let kind = match path.rsplit(['/', '.']).next().unwrap() {
                "xml" if path.ends_with("svg.xml") => "image/svg+xml",
                "xml" => "application/xml;charset=utf-8",
                "1" | "2" | "3" => "text/xml",
                "txt" => "text/plain",
                "ttf" => "font/ttf",
                "png" if !path.ends_with("support-b.png") => "image/png",
                // Among them are support-b.png and empty.css: Acid3 checks that types count.
                _ => "text/html",
            };
            ("200 OK", kind, body)
        }
        _ => ("404 Not Found", "text/html", b"FAIL".to_vec()),
    }
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]);
                let path = request.split(' ').nth(1).unwrap_or_default();
                let (status, kind, body) = answer(path, port);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

#[test]
fn acid_pages_and_visited_links() {
    let browser = Browser {
        port: serve(),
        servo: ServoBuilder::default().build(),
    };
    check_visited(&browser);
    check_acid2(&browser);
    check_acid3(&browser);
    check_touching_boxes(&browser);
}
