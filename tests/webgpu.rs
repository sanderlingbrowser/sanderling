//! WebGPU is in a process of its own for each site, which is locked in and may crash. On Linux only,
//! where the test can look at the processes. It needs a driver for Vulkan, such as Mesa's lavapipe.

#![cfg(all(target_os = "linux", feature = "webgpu"))]

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Shows a triangle over the whole canvas whose red comes out of a compute shader.
const PAGE: &str = r#"<!DOCTYPE html><style>body { margin: 0 }</style>
<canvas width=300 height=200></canvas>
<script>
let state = "", step = "", lost = "", sum = 0, scope = "", uncaptured = "", frames = 0, device, late = "", green = 0;
async function start() {
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) { state = "no adapter"; return; }
    step = "device";
    device = await adapter.requestDevice();
    device.lost.then((info) => lost = `${info.reason}: ${info.message}`);
    device.onuncapturederror = (event) => uncaptured = event.error.constructor.name;

    step = "buffer";
    const buffer = device.createBuffer({ size: 16, usage: GPUBufferUsage.STORAGE |
        GPUBufferUsage.COPY_SRC | GPUBufferUsage.COPY_DST });
    device.queue.writeBuffer(buffer, 0, new Float32Array([0.25, 0.25, 0.25, 0.25]));
    const double = device.createComputePipeline({ layout: "auto", compute: {
        module: device.createShaderModule({ code: `
            @group(0) @binding(0) var<storage, read_write> data: array<f32>;
            @compute @workgroup_size(4) fn main(@builtin(global_invocation_id) id: vec3u) {
                data[id.x] *= 2.0;
            }` }) } });
    const encoder = device.createCommandEncoder();
    const pass = encoder.beginComputePass();
    pass.setPipeline(double);
    pass.setBindGroup(0, device.createBindGroup({ layout: double.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: { buffer } }] }));
    pass.dispatchWorkgroups(1);
    pass.dispatchWorkgroups(1);
    pass.end();
    const copy = device.createBuffer({ size: 16, usage: GPUBufferUsage.MAP_READ |
        GPUBufferUsage.COPY_DST });
    encoder.copyBufferToBuffer(buffer, 0, copy, 0, 16);
    device.queue.submit([encoder.finish()]);
    step = "map";
    await copy.mapAsync(GPUMapMode.READ);
    sum = new Float32Array(copy.getMappedRange()).reduce((a, b) => a + b);
    copy.unmap();

    step = "scope";
    device.pushErrorScope("validation");
    device.createBuffer({ size: 4, usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.STORAGE });
    scope = (await device.popErrorScope())?.constructor.name;
    device.createBuffer({ size: 4, usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.STORAGE });

    step = "canvas";
    const context = document.querySelector("canvas").getContext("webgpu");
    const format = navigator.gpu.getPreferredCanvasFormat();
    context.configure({ device, format });
    const shader = device.createShaderModule({ code: `
        @group(0) @binding(0) var<storage, read> data: array<f32>;
        @vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
            return vec4f(f32(i & 1) * 4.0 - 1.0, f32(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
        }
        @fragment fn color() -> @location(0) vec4f { return vec4f(data[0], ${green}.0, 0.0, 1.0); }` });
    step = "pipeline";
    const pipeline = await device.createRenderPipelineAsync({ layout: "auto",
        vertex: { module: shader }, fragment: { module: shader, targets: [{ format }] } });
    const colors = device.createBindGroup({ layout: pipeline.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: { buffer } }] });
    function draw() {
        frames += 1;
        const encoder = device.createCommandEncoder();
        const pass = encoder.beginRenderPass({ colorAttachments: [{
            view: context.getCurrentTexture().createView(),
            loadOp: "clear", clearValue: [0, 0, 1, 1], storeOp: "store" }] });
        pass.setPipeline(pipeline);
        pass.setBindGroup(0, colors);
        pass.draw(3);
        pass.end();
        device.queue.submit([encoder.finish()]);
        if (!lost) requestAnimationFrame(draw);
    }
    draw();
    state = "drawing";
}
const run = () => start().catch((error) => state = String(error));
if (navigator.gpu) run(); else state = "none";
</script>"#;

/// A worker with a device of its own, which hears of its errors and of its end.
const WORKER: &str = r#"
var worker = [];
var helper = new Worker(URL.createObjectURL(new Blob([`(async () => {
    const adapter = await navigator.gpu.requestAdapter();
    // Nobody hears of a device that has been collected.
    const device = self.device = await adapter.requestDevice();
    device.lost.then((info) => postMessage(info.message));
    device.onuncapturederror = (event) => postMessage(event.error.constructor.name);
    device.createBuffer({ size: 4, usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.STORAGE });
})().catch((error) => postMessage(String(error)))`])));
helper.onmessage = (event) => worker.push(event.data);
1"#;

fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines
                .next()
                .unwrap_or(Ok(String::new()))
                .unwrap_or_default();
            while lines
                .next()
                .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
            {}
            let body = if first.contains("/plain") { "plain" } else { PAGE };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body.as_bytes());
        }
    });
    port
}

fn wait_until(servo: &Servo, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}, with {:?}", graphics());
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

/// The processes with WebGL that this one has started.
fn graphics() -> Vec<String> {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .flat_map(|children| {
            let children = children.split_whitespace().map(str::to_owned);
            children.collect::<Vec<_>>()
        })
        .filter(|process| {
            let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&arguments).contains("--graphics-process")
        })
        .collect()
}

fn ask(servo: &Servo, view: &WebView, script: &str) -> Option<f64> {
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
    wait_until(servo, script, || answer.borrow().is_some());
    match answer.take() {
        Some(Ok(JSValue::Number(number))) => Some(number),
        _ => None,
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
fn webgpu_draws_in_a_process_for_each_site() {
    // SAFETY: no other thread is running yet that reads them.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    assert!(!sanderling::engine::preferences(true).dom_webgpu_enabled);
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
    let port = serve();
    let open = |host: &str, path: &str| {
        let url = Url::parse(&format!("http://{host}:{port}/{path}")).unwrap();
        WebViewBuilder::new(&servo, context.clone()).url(url).build()
    };
    let color = |view: &WebView| {
        view.paint();
        let picture = context.read_to_image(servo::DeviceIntRect::from_size(
            servo::DeviceIntSize::new(300, 200),
        ));
        picture.map(|picture| picture.get_pixel(150, 100).0)
    };
    let is_red = |view: &WebView| color(view) == Some([255, 0, 0, 255]);
    let wait_for_state = |view: &WebView| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while matches!(&*text(&servo, view, "typeof state === 'string' ? state : ''"), "") {
            let is_late = Instant::now() > deadline;
            assert!(!is_late, "waits for: {}", text(&servo, view, "step + ' ' + uncaptured + lost"));
        }
        text(&servo, view, "state")
    };

    // Without WebGPU there is no such process.
    let plain = open("127.0.0.1", "plain");
    wait_until(&servo, "a plain page", || {
        ask(&servo, &plain, "document.body?.textContent === 'plain' ? 1 : 0") == Some(1.0)
    });
    assert!(graphics().is_empty());
    drop(plain);

    let first = open("127.0.0.1", "");
    assert_eq!(wait_for_state(&first), "drawing");
    wait_until(&servo, "a picture", || is_red(&first));
    assert_eq!(ask(&servo, &first, "sum"), Some(4.0));
    assert_eq!(text(&servo, &first, "scope"), "GPUValidationError");
    assert_eq!(text(&servo, &first, "uncaptured"), "GPUValidationError");
    let processes = graphics();
    let [process] = &processes[..] else {
        panic!("{processes:?}");
    };

    assert_eq!(ask(&servo, &first, WORKER), Some(1.0));
    wait_until(&servo, "an error in the worker", || {
        text(&servo, &first, "worker.join()") == "GPUValidationError"
    });
    assert_eq!(graphics(), processes);

    // It is locked in, and has the driver in the browser's place.
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    assert!(status.contains("Seccomp:\t2"), "{status}");
    let has_driver = |process: &str| {
        let maps = fs::read_to_string(format!("/proc/{process}/maps")).unwrap();
        maps.contains("libvulkan")
    };
    assert!(has_driver(process));
    assert!(!has_driver("self"));

    // Another site has another one, which ends with its pages.
    let second = open("localhost", "");
    assert_eq!(wait_for_state(&second), "drawing");
    wait_until(&servo, "the other site", || is_red(&second));
    assert_eq!(graphics().len(), 2);
    drop(second);
    wait_until(&servo, "the end of one", || graphics() == processes);

    // After a crash the page hears that its device is lost, and can go on in the same canvas.
    let killed = std::process::Command::new("kill").args(["-9", process]).status();
    assert!(killed.unwrap().success());
    wait_until(&servo, "the news", || {
        text(&servo, &first, "lost") == "unknown: WebGPU has crashed"
    });
    wait_until(&servo, "the news in the worker", || {
        text(&servo, &first, "worker.join()") == "GPUValidationError,WebGPU has crashed"
    });
    let again = "state = lost = ''; green = 1; run(); 1";
    assert_eq!(ask(&servo, &first, again), Some(1.0));
    assert_eq!(wait_for_state(&first), "drawing");
    wait_until(&servo, "a picture after the crash", || color(&first) == Some([255, 255, 0, 255]));
    let now = graphics();
    assert!(now.len() == 1 && now != processes, "{now:?}");

    // The browser does not wait for a process that takes in nothing more, whatever the page asks it
    // for. Pages of other sites open as before, and this one can be closed.
    let stopped = std::process::Command::new("kill").args(["-STOP", &now[0]]).status();
    assert!(stopped.unwrap().success());
    let many = "for (let i = 0; i < 5000; i++) navigator.gpu.requestAdapter(); 1";
    assert_eq!(ask(&servo, &first, many), Some(1.0));
    let third = open("localhost", "");
    assert_eq!(wait_for_state(&third), "drawing");
    drop(first);
    wait_until(&servo, "the third site", || is_red(&third));
    // It cannot end by itself, so the browser does it.
    wait_until(&servo, "the end of the first", || !graphics().contains(&now[0]));

    drop(third);
    wait_until(&servo, "the end", || graphics().is_empty());
}
