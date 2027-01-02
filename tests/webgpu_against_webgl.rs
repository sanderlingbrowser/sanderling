//! Draws the same scene with WebGL 2 and with WebGPU, each as pages usually do: many small
//! triangles, whose places and colors change in every frame. Run it by hand, with
//! `--ignored --nocapture`, in a release build. The variable `SANDERLING_TEST_TRIANGLES` takes other
//! numbers of triangles, separated by commas. Few of them only show how often the engine lets a page
//! draw, which is about 64 times a second on Windows. Prints how many frames a second each page gets, and
//! how many milliseconds its script needs for one.

#![cfg(all(feature = "webgl", feature = "webgpu"))]

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const PAGE: &str = r#"<!DOCTYPE html><style>body { margin: 0 } canvas { display: block }</style>
<canvas width=1920 height=1080></canvas>
<script>
const [kind, count] = location.search.slice(1).split(",");
const draws = Number(count), canvas = document.querySelector("canvas");
let state = "", frames = 0, spent = 0;
const places = Array.from({ length: draws }, () => [Math.random() * 2 - 1, Math.random() * 2 - 1]);

function startWebGL() {
    const gl = canvas.getContext("webgl2");
    if (!gl) throw new Error("no WebGL 2");
    const program = gl.createProgram();
    const add = (type, source) => {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
    };
    add(gl.VERTEX_SHADER, `#version 300 es
        uniform vec4 place;
        void main() {
            gl_Position = vec4(place.x + float(gl_VertexID & 1) * 0.01,
                place.y + float(gl_VertexID >> 1) * 0.01, 0.0, 1.0);
        }`);
    add(gl.FRAGMENT_SHADER, `#version 300 es
        precision highp float; uniform vec4 place; out vec4 color;
        void main() { color = vec4(place.zw, 0.0, 1.0); }`);
    gl.linkProgram(program);
    gl.useProgram(program);
    const place = gl.getUniformLocation(program, "place");
    return () => {
        gl.clearColor(0, 0, frames % 2, 1);
        gl.clear(gl.COLOR_BUFFER_BIT);
        for (let i = 0; i < draws; i++) {
            gl.uniform4f(place, places[i][0], places[i][1], frames % 2, 1);
            gl.drawArrays(gl.TRIANGLES, 0, 3);
        }
    };
}

async function startWebGPU() {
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
    // One buffer for all triangles, which each find their part in.
    const layout = device.createBindGroupLayout({ entries: [{ binding: 0,
        visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT,
        buffer: { hasDynamicOffset: true } }] });
    const pipeline = device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [layout] }),
        vertex: { module }, fragment: { module, targets: [{ format }] } });
    const buffer = device.createBuffer({ size: draws * 256,
        usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    const group = device.createBindGroup({ layout,
        entries: [{ binding: 0, resource: { buffer, size: 16 } }] });
    const numbers = new Float32Array(draws * 64);
    return () => {
        for (let i = 0; i < draws; i++) {
            numbers[i * 64] = places[i][0];
            numbers[i * 64 + 1] = places[i][1];
            numbers[i * 64 + 2] = frames % 2;
            numbers[i * 64 + 3] = 1;
        }
        device.queue.writeBuffer(buffer, 0, numbers);
        const encoder = device.createCommandEncoder();
        const pass = encoder.beginRenderPass({ colorAttachments: [{
            view: context.getCurrentTexture().createView(),
            loadOp: "clear", clearValue: [0, 0, frames % 2, 1], storeOp: "store" }] });
        pass.setPipeline(pipeline);
        for (let i = 0; i < draws; i++) {
            pass.setBindGroup(0, group, [i * 256]);
            pass.draw(3);
        }
        pass.end();
        device.queue.submit([encoder.finish()]);
    };
}

async function start() {
    const paint = await (kind === "webgl" ? startWebGL() : startWebGPU());
    (function draw() {
        const before = performance.now();
        paint();
        spent += performance.now() - before;
        frames += 1;
        requestAnimationFrame(draw);
    })();
    state ||= "drawing";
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

#[test]
#[ignore = "only measures"]
fn webgpu_against_webgl() {
    // On another computer than the one that has built it, the variable says where the browser is.
    const PROGRAM: &str = "SANDERLING_CONTENT_PROGRAM";
    if std::env::var_os(PROGRAM).is_none() {
        // SAFETY: no other thread is running yet that reads them.
        unsafe { std::env::set_var(PROGRAM, env!("CARGO_BIN_EXE_sanderling")) };
    }
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(1920, 1080)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { multiprocess: true, ..Opts::default() })
        .preferences(Preferences {
            dom_webgpu_enabled: true,
            ..sanderling::engine::preferences(true)
        })
        .build();
    let port = serve();
    // In turns, as other programs can slow the computer down for a while.
    let counts = std::env::var("SANDERLING_TEST_TRIANGLES");
    let counts = counts.unwrap_or("2000,10000,30000,60000".to_owned());
    for draws in counts.split(',').map(|count| count.parse::<u32>().unwrap()) {
        for kind in ["webgl", "webgpu", "webgl", "webgpu"] {
            let window = Rc::new(Window::default());
            let url = format!("http://127.0.0.1:{port}/?{kind},{draws}");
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
                    // Sleeping takes at least 15 milliseconds on Windows.
                    thread::yield_now();
                }
            };
            show(Duration::from_secs(2));
            let state = ask(&servo, &view, "state");
            assert_eq!(state, JSValue::String("drawing".into()), "{kind}, {draws} draws");
            let read = || match ask(&servo, &view, "frames + spent / 1e6") {
                // Both in one answer, so that they belong together.
                JSValue::Number(both) => (Instant::now(), both.trunc(), both.fract() * 1e6),
                other => panic!("{other:?}"),
            };
            let before = read();
            show(Duration::from_secs(3));
            let after = read();
            let frames = after.1 - before.1;
            println!(
                "{draws:6} triangles, {kind:6}: {:6.1} frames a second, script {:6.2} ms",
                frames / (after.0 - before.0).as_secs_f64(),
                (after.2 - before.2) / frames,
            );
        }
    }
}
