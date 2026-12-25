//! Checks what charts need to know about the elements inside a drawing: how much space they take
//! up, where they are on the page, and which one is below the mouse. Google Finance showed no
//! chart without that. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Scripts with what they give. Chromium gives the same.
const CHECKS: &[(&str, &str)] = &[
    // The space of shapes, without strokes and without their own transform.
    ("box(rect)", "10 20 30 40"),
    ("box(circle)", "40 40 20 20"),
    ("box(path)", "0 0 100 50"),
    ("box(line)", "0 5 50 0"),
    ("box(group)", "110 20 30 40"),
    ("box(percent)", "0 0 200 50"),
    ("box(empty)", "0 0 0 0"),
    ("box(polygon)", "0 0 10 10"),
    // Also when nothing is drawn, as charts measure before they show.
    ("box(hidden)", "1 2 3 4"),
    // Text is as wide as other text of the page, wherever it is anchored.
    ("near(text.getBBox().width, span.offsetWidth)", "true"),
    ("near(text.getBBox().x, 100 - span.offsetWidth)", "true"),
    (
        "near(text.getComputedTextLength(), span.offsetWidth)",
        "true",
    ),
    (
        "text.getBBox().height > 10 && text.getBBox().height < 40",
        "true",
    ),
    ("near(faded.getBBox().width, span.offsetWidth)", "true"),
    (
        "text.getSubStringLength(0, 3) < text.getComputedTextLength()",
        "true",
    ),
    (
        "near(spaced.getBBox().width, span.offsetWidth + 60, 11)",
        "true",
    ),
    // Colours of the stylesheet in attributes, and attributes that text inherits from a group.
    ("getComputedStyle(tint).stopColor", "rgb(0, 128, 0)"),
    ("getComputedStyle(colored).stroke", "rgb(0, 128, 0)"),
    (
        "getComputedStyle(label).fontSize + getComputedStyle(label).textAnchor",
        "10pxend",
    ),
    ("label.getBBox().width < text.getBBox().width * 0.6", "true"),
    // Lengths along a path.
    ("path.getTotalLength()", "150"),
    ("point(path.getPointAtLength(120))", "100 20"),
    ("line.getTotalLength()", "50"),
    // Places on the page. The first drawing starts at 20, 10.
    ("screen(rect)", "1 0 0 1 20 10"),
    ("screen(inGroup)", "1 0 0 1 120 10"),
    ("client(rect)", "30 30 30 40"),
    ("client(inGroup)", "130 30 30 40"),
    ("client(notDrawn)", "0 0 0 0"),
    // The second is twice as large as its units, from 20, 320.
    ("screen(scaled)", "2 0 0 2 20 320"),
    ("client(scaled)", "40 340 20 20"),
    (
        "point(at(40, 340).matrixTransform(scaled.getScreenCTM().inverse()))",
        "10 10",
    ),
    (
        "svg.ownerSVGElement === null && rect.ownerSVGElement === svg",
        "true",
    ),
    ("rect.viewportElement === svg", "true"),
    // The transform, as d3 reads it for its animations.
    ("turned.transform.baseVal.numberOfItems", "3"),
    ("turned.transform.baseVal.getItem(1).angle", "90"),
    (
        "matrix(turned.transform.baseVal.consolidate().matrix)",
        "0 2 -2 0 10 20",
    ),
    ("rect.transform.baseVal.consolidate()", "null"),
    // What is below the mouse.
    ("under(35, 35)", "rect"),
    ("under(135, 35)", "inGroup"),
    ("under(70, 60)", "circle"),
    // The corner of the circle's box, and next to the line of a path without a fill.
    ("under(79, 69)", "svg"),
    ("under(80, 13)", "path"),
    ("under(80, 25)", "svg"),
    ("under(45, 345)", "scaled"),
    // Charts lay an empty rectangle over all of it, for the mouse.
    (
        "(cover.setAttribute('pointer-events', 'all'), under(35, 35))",
        "cover",
    ),
    (
        "(cover.setAttribute('pointer-events', 'none'), under(35, 35))",
        "rect",
    ),
];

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

fn wait_until(servo: &Servo, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn charts_can_measure_and_be_pointed_at() {
    // The same as in src/browser.rs.
    stylo_static_prefs::set_pref!("layout.css.svg-properties.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.transform-box.enabled", true);
    stylo_static_prefs::set_pref!("layout.css.appearance.enabled", true);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(500, 600)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .build();
    wait_until(&servo, "the empty page it starts with", || {
        page.is_loaded.get()
    });
    page.is_loaded.set(false);
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pages/chart.html");
    webview.load(Url::from_file_path(file).unwrap());
    wait_until(&servo, "page load", || page.is_loaded.get());

    let run = |script: &str| {
        let result = Rc::new(RefCell::new(None));
        let answer = result.clone();
        webview.evaluate_javascript(format!("String({script})"), move |value| {
            *answer.borrow_mut() = Some(value);
        });
        wait_until(&servo, script, || result.borrow().is_some());
        match result.take().unwrap() {
            Ok(JSValue::String(text)) => text,
            other => format!("{other:?}"),
        }
    };
    let wrong: Vec<_> = CHECKS
        .iter()
        .map(|(script, expected)| (script, run(script), expected))
        .filter(|(_, result, expected)| result != *expected)
        .collect();
    assert!(wrong.is_empty(), "script, result, expected: {wrong:#?}");

    let count = |x, y, width, height, is_counted: &dyn Fn([u8; 4]) -> bool| {
        // From the bottom, as in OpenGL.
        let area = servo::DeviceIntRect::from_origin_and_size(
            servo::DeviceIntPoint::new(x, 600 - y - height),
            servo::DeviceIntSize::new(width, height),
        );
        let image = context.read_to_image(area).unwrap();
        image.pixels().filter(|pixel| is_counted(pixel.0)).count()
    };
    // A mask with the address of the page, one that is not there, and the same text in two
    // drawings: all of these were not drawn at all.
    for (name, x, y) in [("mask", 60, 510), ("no mask", 160, 510)] {
        let is_drawn = || count(x, y, 1, 1, &|pixel| pixel[0] < 50) == 1;
        run("setMasks()");
        wait_until(&servo, name, is_drawn);
    }
    // A line in a colour of the stylesheet, from 320, 105.
    let green = count(330, 107, 10, 6, &|pixel| pixel[0] < 50 && pixel[1] > 100);
    assert_eq!(green, 60, "the line has its colour");
    // Charts put a slider that cannot be seen over the drawing, for people who use a keyboard.
    let slider = count(250, 550, 200, 40, &|pixel| pixel != [255; 4]);
    assert_eq!(slider, 0, "the slider is hidden");
    for x in [20, 120] {
        let has_text = || count(x, 550, 80, 40, &|pixel| pixel[0] < 100) > 20;
        wait_until(&servo, "text in two drawings", has_text);
    }
}
