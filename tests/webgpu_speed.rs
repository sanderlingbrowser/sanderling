//! What WebGPU costs: run it by hand, with `--ignored --nocapture`, in a release build. Prints for
//! each page how many frames it got a second, how long its script took for one, and how long the
//! three processes worked for one.

#![cfg(all(target_os = "linux", feature = "webgpu"))]

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Draws as many small triangles as the address says, each with settings of its own.
const PAGE: &str = r#"<!DOCTYPE html><style>body { margin: 0 } canvas { display: block }</style>
<script>
const [width, height, draws, uploads] = location.search.slice(1).split(",").map(Number);
let state = "", frames = 0, spent = 0;
async function start() {
    const canvas = document.createElement("canvas");
    Object.assign(canvas, { width, height });
    document.body.append(canvas);
    const device = await (await navigator.gpu.requestAdapter()).requestDevice();
    device.onuncapturederror = (event) => state = event.error.message;
    const context = canvas.getContext("webgpu");
    const format = navigator.gpu.getPreferredCanvasFormat();
    context.configure({ device, format });
    const module = device.createShaderModule({ code: `
        @group(0) @binding(0) var<uniform> place: vec4f;
        @vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
            return vec4f(place.x + f32(i & 1) * 0.01, place.y + f32(i >> 1) * 0.01, 0.0, 1.0);
        }
        @fragment fn color() -> @location(0) vec4f { return vec4f(place.zw, 0.0, 1.0); }` });
    const pipeline = device.createRenderPipeline({ layout: "auto",
        vertex: { module }, fragment: { module, targets: [{ format }] } });
    const things = Array.from({ length: Math.max(draws, uploads) }, (_, i) => {
        const buffer = device.createBuffer({ size: 16,
            usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
        const place = new Float32Array([Math.random() * 2 - 1, Math.random() * 2 - 1, 1, 1]);
        device.queue.writeBuffer(buffer, 0, place);
        const group = device.createBindGroup({ layout: pipeline.getBindGroupLayout(0),
            entries: [{ binding: 0, resource: { buffer } }] });
        return { buffer, place, group };
    });
    function draw() {
        const before = performance.now();
        for (let i = 0; i < uploads; i++) {
            things[i].place[2] = frames % 2;
            device.queue.writeBuffer(things[i].buffer, 0, things[i].place);
        }
        const encoder = device.createCommandEncoder();
        const pass = encoder.beginRenderPass({ colorAttachments: [{
            view: context.getCurrentTexture().createView(),
            loadOp: "clear", clearValue: [0, 0, frames % 2, 1], storeOp: "store" }] });
        pass.setPipeline(pipeline);
        for (let i = 0; i < draws; i++) {
            pass.setBindGroup(0, things[i].group);
            pass.draw(3);
        }
        pass.end();
        device.queue.submit([encoder.finish()]);
        spent += performance.now() - before;
        frames += 1;
        requestAnimationFrame(draw);
    }
    draw();
    state = "drawing";
}
onload = () => start().catch((error) => state = String(error));
</script>"#;

#[derive(Default)]
struct Window {
    has_picture: Cell<bool>,
}

impl WebViewDelegate for Window {
    fn notify_new_frame_ready(&self, _: WebView) {
        self.has_picture.set(true);
    }
}

const PAGES: [(&str, [u32; 4]); 5] = [
    ("small picture", [300, 200, 0, 0]),
    ("1920x1080", [1920, 1080, 0, 0]),
    ("3840x2160", [3840, 2160, 0, 0]),
    ("1000 draws", [300, 200, 1000, 0]),
    ("3000 draws, 1000 uploads", [300, 200, 3000, 1000]),
];

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let _ = lines
                .take_while(|line| line.as_ref().is_ok_and(|line| !line.is_empty()))
                .count();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n{PAGE}",
                PAGE.len()
            );
        }
    });
    port
}

fn ask(servo: &Servo, view: &WebView, script: &str) -> JSValue {
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
    let deadline = Instant::now() + Duration::from_secs(30);
    while answer.borrow().is_none() {
        assert!(Instant::now() < deadline, "no answer: {script}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    answer.take().unwrap().unwrap_or(JSValue::Undefined)
}

fn number(servo: &Servo, view: &WebView, script: &str) -> f64 {
    match ask(servo, view, script) {
        JSValue::Number(number) => number,
        other => panic!("{script}: {other:?}"),
    }
}

/// Milliseconds that the processes have worked: this one, that with the page, that with the card.
fn worked() -> [f64; 3] {
    let time = |process: &str| {
        let stat = fs::read_to_string(format!("/proc/{process}/stat")).unwrap_or_default();
        let fields = stat
            .rsplit(')')
            .next()
            .unwrap()
            .split_whitespace()
            .skip(11)
            .take(2);
        fields
            .map(|ticks| ticks.parse::<f64>().unwrap() * 10.)
            .sum::<f64>()
    };
    let mut times = [time("self"), 0., 0.];
    for thread in fs::read_dir("/proc/self/task").unwrap() {
        let children = thread.unwrap().path().join("children");
        for child in fs::read_to_string(children)
            .unwrap_or_default()
            .split_whitespace()
        {
            let line = fs::read(format!("/proc/{child}/cmdline")).unwrap_or_default();
            let line = String::from_utf8_lossy(&line);
            if line.contains("--content-process") {
                times[1] += time(child);
            } else if line.contains("--graphics-process") {
                times[2] += time(child);
            }
        }
    }
    times
}

#[test]
#[ignore = "only measures"]
fn webgpu_speed() {
    // Two builds can be compared in turns if each finds its own program.
    const PROGRAM: &str = "SANDERLING_CONTENT_PROGRAM";
    if std::env::var_os(PROGRAM).is_none() {
        // SAFETY: no other thread is running yet that reads them.
        unsafe { std::env::set_var(PROGRAM, env!("CARGO_BIN_EXE_sanderling")) };
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(1920, 1080)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_webgpu_enabled: true,
            ..sanderling::engine::preferences(true)
        })
        .build();
    let port = serve();
    println!(
        "{:26} {:>6} {:>8} {:>8} {:>8} {:>8}",
        "", "fps", "script", "browser", "page", "card"
    );
    for (name, numbers) in PAGES {
        let [width, height, draws, uploads] = numbers;
        let url = format!("http://127.0.0.1:{port}/?{width},{height},{draws},{uploads}");
        let window = Rc::new(Window::default());
        let view = WebViewBuilder::new(&servo, context.clone())
            .delegate(window.clone())
            .url(Url::parse(&url).unwrap())
            .build();
        let show = |time: Duration| {
            let end = Instant::now() + time;
            while Instant::now() < end {
                servo.spin_event_loop();
                if window.has_picture.take() {
                    view.paint();
                    context.present();
                }
                thread::sleep(Duration::from_millis(1));
            }
        };
        show(Duration::from_secs(2));
        let state = ask(&servo, &view, "state");
        if state != JSValue::String("drawing".into()) {
            println!("{name:26} {state:?}");
            continue;
        }
        let read = || {
            let frames = number(&servo, &view, "frames");
            (
                Instant::now(),
                frames,
                number(&servo, &view, "spent"),
                worked(),
            )
        };
        let before = read();
        show(Duration::from_secs(4));
        let after = read();
        let frames = after.1 - before.1;
        let each = |before: f64, after: f64| (after - before) / frames;
        println!(
            "{name:26} {:6.1} {:8.2} {:8.2} {:8.2} {:8.2}",
            frames / (after.0 - before.0).as_secs_f64(),
            each(before.2, after.2),
            each(before.3[0], after.3[0]),
            each(before.3[1], after.3[1]),
            each(before.3[2], after.3[2]),
        );
    }
}
