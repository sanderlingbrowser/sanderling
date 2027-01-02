//! What a page draws with WebGPU looks the same on the screen and to the page's own scripts, whether
//! pictures stay on the graphics card or are copied. It needs a driver for Vulkan, such as Mesa's
//! lavapipe, or for Metal.

#![cfg(feature = "webgpu")]

use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Each canvas has a red, a green, a blue and a half transparent blue quarter. The last one changes
/// its size on the way. Below them are two canvases of a worker, which draws yellow with WebGPU into
/// the one and cyan without it into the other.
const PAGE: &str = r#"<!DOCTYPE html><style>body { margin: 0 } canvas { display: block }</style><body>
<script>
let state = "", seen = [];
const KINDS = [["bgra8unorm", "opaque"], ["rgba8unorm", "opaque"],
    ["bgra8unorm", "premultiplied"], ["rgba8unorm", "premultiplied"]];
async function start() {
    const adapter = await navigator.gpu.requestAdapter();
    const device = await adapter.requestDevice();
    device.addEventListener("uncapturederror", (event) => state = event.error.message);
    const draws = KINDS.map(([format, alphaMode], index) => {
        const canvas = document.body.appendChild(document.createElement("canvas"));
        [canvas.width, canvas.height] = index == 3 ? [20, 10] : [60, 40];
        const context = canvas.getContext("webgpu");
        context.configure({ device, format, alphaMode });
        const module = device.createShaderModule({ code: `
            @vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
                return vec4f(vec2f(f32(i & 1u), f32(i >> 1u)) * 4.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn color(@builtin(position) at: vec4f) -> @location(0) vec4f {
                if (at.y < 20.0) {
                    return select(vec4f(0.0, 1.0, 0.0, 1.0), vec4f(1.0, 0.0, 0.0, 1.0), at.x < 30.0);
                }
                return select(vec4f(0.0, 0.0, 0.5, 0.5), vec4f(0.0, 0.0, 1.0, 1.0), at.x < 30.0);
            }` });
        const pipeline = device.createRenderPipeline({ layout: "auto",
            vertex: { module }, fragment: { module, targets: [{ format }] } });
        return (width, height, isLast) => {
            if (canvas.width != width) [canvas.width, canvas.height] = [width, height];
            const encoder = device.createCommandEncoder();
            const pass = encoder.beginRenderPass({ colorAttachments: [{
                view: context.getCurrentTexture().createView(),
                loadOp: "clear", storeOp: "store", clearValue: isLast ? [0, 0, 0, 0] : [1, 1, 1, 1] }] });
            pass.setPipeline(pipeline);
            if (isLast) pass.draw(3);
            pass.end();
            device.queue.submit([encoder.finish()]);
            return canvas;
        };
    });
    startWorker();
    const look = (source) => {
        const flat = new OffscreenCanvas(60, 40).getContext("2d");
        flat.drawImage(source, 0, 0);
        return [[15, 10], [45, 10], [15, 30], [45, 30]].map(([x, y]) =>
            [...flat.getImageData(x, y, 1, 1).data].join()).join(" ");
    };
    for (let frame = 0; frame < 20; frame++) {
        await new Promise(requestAnimationFrame);
        // All are white before the last one, so that old pictures show. The last frame is the only one
        // that the page looks at, in the task that draws it and later.
        for (const draw of draws) {
            const canvas = draw(60, 40, frame == 19);
            if (frame == 19) seen.push(look(canvas));
        }
    }
    await new Promise((done) => setTimeout(done, 300));
    for (const draw of draws.keys()) seen.push(look(document.querySelectorAll("canvas")[draw]));
    state ||= "drawn";
}
function startWorker() {
    const worker = new Worker(URL.createObjectURL(new Blob([`onmessage = async ({ data: [one, other] }) => {
        try {
            const plain = other.getContext("2d");
            plain.fillStyle = "cyan";
            plain.fillRect(0, 0, 60, 40);
            const adapter = await navigator.gpu.requestAdapter();
            const device = await adapter.requestDevice();
            device.onuncapturederror = (event) => postMessage(event.error.message);
            const context = one.getContext("webgpu");
            context.configure({ device, format: "bgra8unorm" });
            for (let frame = 0; frame < 8; frame++) {
                await new Promise((done) => setTimeout(done, 20));
                const encoder = device.createCommandEncoder();
                encoder.beginRenderPass({ colorAttachments: [{
                    view: context.getCurrentTexture().createView(),
                    loadOp: "clear", storeOp: "store",
                    clearValue: frame == 7 ? [1, 1, 0, 1] : [1, 0, 1, 1] }] }).end();
                device.queue.submit([encoder.finish()]);
            }
            // The canvases go on showing what the worker has drawn.
            setTimeout(close, 300);
        } catch (error) { postMessage(String(error)); }
    }`])));
    worker.onmessage = (event) => state = event.data;
    const canvases = [0, 1].map(() => {
        const canvas = document.body.appendChild(document.createElement("canvas"));
        [canvas.width, canvas.height] = [60, 40];
        return canvas.transferControlToOffscreen();
    });
    worker.postMessage(canvases, canvases);
}
start().catch((error) => state = String(error));
</script>"#;

fn wait_until(servo: &Servo, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

fn text(servo: &Servo, view: &WebView, script: &str) -> String {
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
    wait_until(servo, script, || answer.borrow().is_some());
    match answer.take() {
        Some(Ok(JSValue::String(text))) => text,
        other => format!("{other:?}"),
    }
}

#[test]
fn pictures_look_the_same_everywhere() {
    const COPY: &str = "SANDERLING_WEBGL_COPY";
    if std::env::var_os(COPY).is_none() {
        // There is one browser in a process.
        let copying = Command::new(std::env::current_exe().unwrap())
            .arg("--nocapture")
            .env(COPY, "1")
            .status();
        assert!(copying.unwrap().success(), "fails with copied pictures");
    }
    // On another computer than the one that has built it, the variable says where the browser is.
    if std::env::var_os("SANDERLING_CONTENT_PROGRAM").is_none() {
        // SAFETY: no other thread is running yet that reads them.
        unsafe {
            std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling"));
        }
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(60, 240)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_webgpu_enabled: true,
            ..sanderling::engine::preferences(true)
        })
        .build();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            _ = stream.read(&mut [0; 4096]);
            _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n{PAGE}",
                PAGE.len()
            );
        }
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let view = WebViewBuilder::new(&servo, context.clone())
        .url(url)
        .build();

    let deadline = Instant::now() + Duration::from_secs(30);
    let state = loop {
        view.paint();
        let state = text(&servo, &view, "typeof state === 'string' ? state : ''");
        if !state.is_empty() {
            break state;
        }
        assert!(Instant::now() < deadline, "the page draws nothing");
    };
    assert_eq!(state, "drawn");

    let seen = text(&servo, &view, "seen.join('|')");
    let seen: Vec<_> = seen.split('|').collect();
    assert_eq!(seen.len(), 8);
    for (index, seen) in seen.into_iter().enumerate() {
        let last = if index % 4 < 2 {
            "0,0,128,255"
        } else {
            "0,0,255,128"
        };
        let wanted = format!("255,0,0,255 0,255,0,255 0,0,255,255 {last}");
        // Half of 255 is no whole number, and cards round it either way.
        let numbers = |text: &str| -> Vec<i32> {
            let parts = text.split([' ', ',']).map(|part| part.parse().unwrap());
            parts.collect()
        };
        let (found, expected) = (numbers(seen), numbers(&wanted));
        let is_close = found.len() == expected.len() &&
            found.iter().zip(&expected).all(|(a, b)| a.abs_diff(*b) <= 1);
        assert!(is_close, "the page sees of canvas {index}: {seen}, not {wanted}");
    }

    let whole = servo::DeviceIntRect::from_size(servo::DeviceIntSize::new(60, 240));
    let mut shown = Vec::new();
    wait_until(&servo, "the last pictures", || {
        view.paint();
        let picture = context.read_to_image(whole).unwrap();
        shown = (0..4)
            .flat_map(|canvas| {
                [(15, 10), (45, 10), (15, 30), (45, 30)].map(|(x, y)| (x, y + canvas * 40))
            })
            .map(|(x, y)| picture.get_pixel(x, y).0)
            .collect();
        shown.chunks(4).all(|canvas| canvas[0] != [255; 4])
    });
    let mut before = Vec::new();
    wait_until(&servo, "the worker's pictures", || {
        view.paint();
        let picture = context.read_to_image(whole).unwrap();
        let now = [180, 220].map(|y| picture.get_pixel(30, y).0);
        // So that a failure says what there was instead.
        if before != now {
            println!("the worker's canvases are {now:?}");
            before = now.to_vec();
        }
        now == [[255, 255, 0, 255], [0, 255, 255, 255]]
    });
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        servo.spin_event_loop();
        view.paint();
        thread::sleep(Duration::from_millis(5));
    }
    let picture = context.read_to_image(whole).unwrap();
    let now = [180, 220].map(|y| picture.get_pixel(30, y).0);
    assert_eq!(now, [[255, 255, 0, 255], [0, 255, 255, 255]], "after the worker's end");
    assert_eq!(text(&servo, &view, "state"), "drawn");
    for (index, shown) in shown.chunks(4).enumerate() {
        let last = if index < 2 {
            [0, 0, 128]
        } else {
            [127, 127, 255]
        };
        let wanted = [[255, 0, 0], [0, 255, 0], [0, 0, 255], last];
        let is_close = shown
            .iter()
            .zip(wanted)
            .all(|(shown, wanted)| (0..3).all(|i| shown[i].abs_diff(wanted[i]) <= 1));
        assert!(is_close, "canvas {index} looks like {shown:?}");
    }
}
