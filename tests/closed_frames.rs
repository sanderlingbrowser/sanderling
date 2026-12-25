//! Checks that the memory of frames is freed when a page removes many at once and then goes quiet.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(60);
const MIB: usize = 1024 * 1024;
/// About 60 MiB stay on Linux, and no more after five rounds of such frames.
const KEPT: usize = 100 * MIB;

/// Waits first, so that the browser has tidied up after the load before the frames come. The data
/// of the frames takes 300 MiB.
const PAGE: &str = r#"data:text/html,<!DOCTYPE html><title>started</title><body><script>
setTimeout(() => {
    document.title = "quiet";
    setTimeout(() => {
        const frames = [];
        for (let i = 0; i < 200; i++) {
            const frame = document.createElement("iframe");
            document.body.append(frame);
            frame.contentWindow.data = new frame.contentWindow.Array(200000).fill(1.5);
            frames.push(frame);
        }
        document.title = "made";
        setTimeout(() => {
            frames.forEach(frame => frame.remove());
            document.title = "removed";
        }, 500);
    }, 500);
}, 6000);
</script>"#;

#[derive(Default)]
struct Page {
    title: RefCell<Option<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.title.replace(title);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

fn wait(servo: &Servo, what: &str, is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < TIMEOUT, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn removed_frames_are_freed() {
    if std::env::var_os("SANDERLING_CONTENT_PROGRAM").is_some() {
        // The memory is that of another process, which this does not see.
        return;
    }
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let page = Rc::new(Page::default());
    let _webview = WebViewBuilder::new(&servo, context)
        .url(Url::parse(PAGE).unwrap())
        .delegate(page.clone())
        .build();
    let has_title = |title: &str| page.title.borrow().as_deref() == Some(title);
    wait(&servo, "the page is quiet", || has_title("quiet"));
    // Not every system tells.
    let Some(before) = servo_allocator::process_memory() else {
        return;
    };
    wait(&servo, "the frames are there", || has_title("made"));
    let with_frames = servo_allocator::process_memory().unwrap();
    assert!(with_frames > before + 200 * MIB, "{before} {with_frames}");
    wait(&servo, "the frames are removed", || has_title("removed"));
    let start = Instant::now();
    let mut lowest = usize::MAX;
    while lowest >= before + KEPT {
        assert!(
            start.elapsed() < TIMEOUT,
            "their memory is not freed: {} MiB before, {} with the frames, {} at the least since",
            before / MIB,
            with_frames / MIB,
            lowest / MIB
        );
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
        lowest = lowest.min(servo_allocator::process_memory().unwrap());
    }
}
