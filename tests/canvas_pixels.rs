//! Checks that pixels which canvases and image bitmaps share are copied before one of them changes,
//! and that large pictures are drawn right where only a part of them is visible.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// The red of each pixel in a canvas of 4 by 4 is 10 times its number.
const PAGE: &str = r#"<!DOCTYPE html><title>started</title><script>
const make = size => new OffscreenCanvas(size, size).getContext("2d");
const reds = (context, ...rect) =>
    [...context.getImageData(...rect).data].filter((_, i) => i % 4 == 0).join(" ");
(async () => {
    const context = make(4);
    const image = context.createImageData(4, 4);
    for (let i = 0; i < 16; i++) image.data.set([i * 10, 0, 0, 255], i * 4);
    context.putImageData(image, 0, 0);
    const results = [reds(context, 1, 1, 2, 2), reds(context, 0, 1, 4, 2)];

    // What a page does with its copy does not reach the canvas.
    context.getImageData(0, 0, 4, 4).data.fill(1);
    results.push(reds(context, 0, 0, 4, 1));

    // Nor does what it draws reach a bitmap made before, or one made from that.
    const first = await createImageBitmap(context.canvas);
    const second = await createImageBitmap(first);
    const small = await createImageBitmap(first,
        { resizeWidth: 2, resizeHeight: 2, resizeQuality: "pixelated" });
    const flipped = await createImageBitmap(first, { imageOrientation: "flipY" });
    context.fillStyle = "white";
    context.fillRect(0, 0, 4, 4);
    first.close();
    for (const bitmap of [second, flipped, small]) {
        const target = make(4);
        target.drawImage(bitmap, 0, 0);
        results.push(reds(target, 0, 0, bitmap.width, 1));
    }
    // Pictures that are copied straight into a canvas: moved, over the edge, half transparent,
    // over something else, and with what was drawn before and after.
    const see = make(4);
    see.fillStyle = "rgb(200 0 0 / 0.5)";
    see.fillRect(0, 0, 4, 4);
    const glass = await createImageBitmap(see.canvas);
    const target = make(4);
    target.drawImage(second, 2, 1);
    results.push(reds(target, 0, 1, 4, 2));
    target.drawImage(second, -3, -3);
    results.push(reds(target, 0, 0, 4, 2));
    target.drawImage(glass, 1, 0);
    results.push(reds(target, 0, 0, 4, 1));
    target.fillStyle = "rgb(7 0 0)";
    target.fillRect(0, 0, 1, 1);
    target.drawImage(second, 0, 3);
    results.push(reds(target, 0, 0, 1, 4));
    target.clearRect(0, 0, 4, 4);
    target.drawImage(glass, 0, 0);
    results.push(target.getImageData(0, 0, 1, 1).data.join(" "));

    // Of a picture drawn much larger than the canvas, only the visible part is drawn. "source-atop"
    // looks the same on an opaque canvas, and draws all of it.
    const map = make(400);
    const noise = map.createImageData(400, 400);
    for (let i = 0; i < 640000; i++) noise.data[i] = i % 4 == 3 ? 255 : (i * i) >> 7;
    map.putImageData(noise, 0, 0);
    const mapBitmap = await createImageBitmap(map.canvas);
    const mapFile = await createImageBitmap(await map.canvas.convertToBlob());
    let worst = 0;
    for (const picture of [map.canvas, mapBitmap, mapFile]) {
        for (const smooth of [true, false]) {
            for (const angle of [0, 0.4]) {
                for (const rect of [[-3000, -2000, 6400, 5600], [-100.5, -250.25, 500, 600],
                    [30, 100, 60, 50, -1111, -999, 3000, 3300], [20, 20, 9000, 9000],
                    [0, 0, 400, 400, 40, 40, -7000, -7000]]) {
                    const drawings = ["source-over", "source-atop"].map(composition => {
                        const target = make(64);
                        target.fillRect(0, 0, 64, 64);
                        target.imageSmoothingEnabled = smooth;
                        target.globalCompositeOperation = composition;
                        target.rotate(angle);
                        target.drawImage(picture, ...rect);
                        return target.getImageData(0, 0, 64, 64).data;
                    });
                    if (drawings[0].every((value, i) => value == (i % 4 == 3 ? 255 : 0)))
                        results.push("nothing drawn");
                    // One pixel on the edge between two may fall to either.
                    let different = 0;
                    for (let i = 0; i < drawings[0].length; i++)
                        different += Math.abs(drawings[0][i] - drawings[1][i]) > 3;
                    worst = Math.max(worst, different);
                }
            }
        }
    }
    results.push(worst <= 40 ? "same" : worst + " values differ");
    document.title = results.join(", ");
})().catch(error => { document.title = String(error); });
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

#[test]
fn shared_pixels_are_copied_before_they_change() {
    let path = std::env::temp_dir().join(format!("canvas-pixels-{}.html", std::process::id()));
    std::fs::write(&path, PAGE).unwrap();
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            dom_offscreen_canvas_enabled: true,
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let _webview = WebViewBuilder::new(&servo, context)
        .url(Url::from_file_path(&path).unwrap())
        .delegate(page.clone())
        .build();
    let start = Instant::now();
    // The title is empty for a moment, before its text is read.
    let is_waiting = || matches!(page.title.borrow().as_deref(), None | Some("" | "started"));
    while is_waiting() && start.elapsed() < TIMEOUT {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
    let _ = std::fs::remove_file(&path);
    assert_eq!(
        page.title.borrow().as_deref(),
        Some(
            "50 60 90 100, 40 50 60 70 80 90 100 110, 0 10 20 30, \
             0 10 20 30, 120 130 140 150, 50 70, \
             0 0 0 10 0 0 40 50, 150 0 0 0 0 0 0 10, 150 199 199 199, 7 0 0 0, 199 0 0 128, \
             same"
        )
    );
}
