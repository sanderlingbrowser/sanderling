//! Checks that canvases which had no size when their context was made are shown once they have one,
//! and that the page goes on. Such a page used to stop for good: the puzzle with which Proton tells
//! people from programs was never drawn. In a file of its own, because a process can have only one
//! Servo.

use std::cell::Cell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, LoadStatus, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Four canvases on a green page: drawn at once, without a width only and drawn in a later frame,
/// without transparency and only cleared, and made empty a second time.
const PAGE: &str = "<!DOCTYPE html><title>started</title><style>
    body { margin: 0; background: rgb(0, 255, 0) } canvas { float: left }
    </style><body><script>
    const add = (width, height, options) => {
        const canvas = document.createElement('canvas');
        canvas.width = width;
        canvas.height = height;
        const context = canvas.getContext('2d', options);
        canvas.width = canvas.height = 100;
        document.body.append(canvas);
        return context;
    };
    const fill = (context, color) => {
        context.fillStyle = color;
        context.fillRect(0, 0, 100, 100);
    };
    fill(add(0, 0), 'rgb(255, 0, 0)');
    const later = add(0, 100);
    add(0, 0, { alpha: false }).clearRect(0, 0, 100, 100);
    const again = add(0, 0);
    let frames = 0;
    requestAnimationFrame(function next() {
        frames++;
        if (frames == 5) fill(later, 'rgb(0, 0, 255)');
        if (frames == 10) again.canvas.width = 0;
        if (frames == 15) {
            again.canvas.width = 100;
            fill(again, 'rgb(255, 255, 0)');
        }
        if (frames == 30) document.title = 'goes on';
        requestAnimationFrame(next);
    });
    </script>";
const EXPECTED: [[u8; 3]; 4] = [[255, 0, 0], [0, 0, 255], [0, 0, 0], [255, 255, 0]];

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

fn wait_for_load(servo: &Servo, page: &Page) {
    let deadline = Instant::now() + TIMEOUT;
    while !page.is_loaded.get() {
        assert!(Instant::now() < deadline, "the page does not load");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    page.is_loaded.set(false);
}

fn colors(context: &SoftwareRenderingContext) -> [[u8; 3]; 4] {
    let area =
        DeviceIntRect::from_origin_and_size(DeviceIntPoint::zero(), DeviceIntSize::new(400, 100));
    let image = context.read_to_image(area).unwrap();
    [50, 150, 250, 350].map(|x| {
        let [red, green, blue, _] = image.get_pixel(x, 50).0;
        [red, green, blue]
    })
}

#[test]
fn canvases_that_had_no_size_are_shown() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 100)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default().build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .build();
    // The empty page it starts with.
    wait_for_load(&servo, &page);
    webview.load(Url::parse(&format!("data:text/html,{PAGE}")).unwrap());

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let (title, found) = (webview.page_title(), colors(&context));
        if title.as_deref() == Some("goes on") && found == EXPECTED {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{title:?} with {found:?} instead of {EXPECTED:?}"
        );
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}
