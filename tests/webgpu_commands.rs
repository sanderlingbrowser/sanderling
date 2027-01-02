//! What each command of WebGPU costs the script of a page, beside WebGL's. Run it by hand, with
//! `--ignored --nocapture`, in a release build.

#![cfg(all(target_os = "linux", feature = "webgpu"))]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Calls each command many times, and measures every kind apart.
const PAGE: &str = r#"<!DOCTYPE html><script>
const COUNT = 10000, FRAMES = 30, spent = {};
let state = "";
function time(name, work) {
    const before = performance.now();
    for (let i = 0; i < COUNT; i++) work(i);
    spent[name] = (spent[name] ?? 0) + performance.now() - before;
}
async function start() {
    const gl = document.createElement("canvas").getContext("webgl2");
    const program = gl.createProgram();
    const add = (type, source) => {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
    };
    add(gl.VERTEX_SHADER, `#version 300 es
        uniform vec4 place; void main() { gl_Position = place; }`);
    add(gl.FRAGMENT_SHADER, `#version 300 es
        precision highp float; out vec4 color; void main() { color = vec4(1.0); }`);
    gl.linkProgram(program);
    gl.useProgram(program);
    const place = gl.getUniformLocation(program, "place");

    const device = await (await navigator.gpu.requestAdapter()).requestDevice();
    device.onuncapturederror = (event) => state ||= event.error.message;
    const format = "rgba8unorm", size = COUNT * 256;
    const module = device.createShaderModule({ code: `
        @group(0) @binding(0) var<uniform> place: vec4f;
        @vertex fn corner(@location(0) at: f32) -> @builtin(position) vec4f { return place * at; }
        @fragment fn color() -> @location(0) vec4f { return vec4f(1.0); }` });
    const layout = (hasDynamicOffset) => device.createBindGroupLayout({ entries: [{ binding: 0,
        visibility: GPUShaderStage.VERTEX, buffer: { hasDynamicOffset } }] });
    const pipeline = (layout) => device.createRenderPipeline({
        layout: device.createPipelineLayout({ bindGroupLayouts: [layout] }),
        vertex: { module, buffers: [{ arrayStride: 4,
            attributes: [{ shaderLocation: 0, offset: 0, format: "float32" }] }] },
        fragment: { module, targets: [{ format }] } });
    const buffer = device.createBuffer({ size, usage: GPUBufferUsage.UNIFORM |
        GPUBufferUsage.COPY_DST | GPUBufferUsage.VERTEX | GPUBufferUsage.INDEX });
    const group = (layout) => device.createBindGroup({ layout,
        entries: [{ binding: 0, resource: { buffer, size: 16 } }] });
    const [fixed, moving] = [layout(false), layout(true)];
    const [fixedPipeline, movingPipeline] = [pipeline(fixed), pipeline(moving)];
    const [fixedGroup, movingGroup] = [group(fixed), group(moving)];
    const view = device.createTexture({ size: [8, 8], format,
        usage: GPUTextureUsage.RENDER_ATTACHMENT }).createView();
    const numbers = new Float32Array(size / 4), offsets = new Uint32Array(1);
    let kept;

    for (let frame = 0; frame < FRAMES; frame++) {
        time("WebGL uniform4f", () => gl.uniform4f(place, 0, 0, 0, 1));
        time("WebGL drawArrays", () => gl.drawArrays(gl.TRIANGLES, 0, 3));
        gl.finish();
        time("fill an array with 4 numbers", (i) => {
            numbers[i * 64] = numbers[i * 64 + 1] = frame;
            numbers[i * 64 + 2] = numbers[i * 64 + 3] = 1;
        });
        device.queue.writeBuffer(buffer, 0, numbers);
        const encoder = device.createCommandEncoder();
        const pass = encoder.beginRenderPass({ colorAttachments: [{
            view, loadOp: "clear", storeOp: "store" }] });
        pass.setVertexBuffer(0, buffer);
        pass.setIndexBuffer(buffer, "uint32");
        pass.setPipeline(fixedPipeline);
        time("setBindGroup", () => pass.setBindGroup(0, fixedGroup));
        time("draw", () => pass.draw(3));
        time("drawIndexed", () => pass.drawIndexed(3, 1, 0, 0, 0));
        time("setVertexBuffer", () => pass.setVertexBuffer(0, buffer));
        time("setPipeline", () => pass.setPipeline(fixedPipeline));
        pass.setPipeline(movingPipeline);
        time("make an array for an offset", (i) => kept = [i * 256]);
        time("setBindGroup, offset in an array", (i) => pass.setBindGroup(0, movingGroup, [i * 256]));
        time("setBindGroup, offset in a typed array", (i) => {
            offsets[0] = i * 256;
            pass.setBindGroup(0, movingGroup, offsets, 0, 1);
        });
        pass.draw(3);
        pass.end();
        device.queue.submit([encoder.finish()]);
        await device.queue.onSubmittedWorkDone();
    }
    state ||= "done";
}
onload = () => start().catch((error) => state = String(error));
</script>"#;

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
fn webgpu_commands() {
    // Two builds can be compared in turns if each finds its own program.
    const PROGRAM: &str = "SANDERLING_CONTENT_PROGRAM";
    if std::env::var_os(PROGRAM).is_none() {
        // SAFETY: no other thread is running yet that reads them.
        unsafe { std::env::set_var(PROGRAM, env!("CARGO_BIN_EXE_sanderling")) };
    }
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(100, 100)).unwrap());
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
    let url = Url::parse(&format!("http://127.0.0.1:{}/", serve())).unwrap();
    let view = WebViewBuilder::new(&servo, context).url(url).build();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match ask(&servo, &view, "typeof state === 'string' ? state : ''") {
            JSValue::String(state) if state.is_empty() => {}
            JSValue::String(state) if state == "done" => break,
            other => panic!("{other:?}"),
        }
        assert!(Instant::now() < deadline, "too slow");
        thread::sleep(Duration::from_millis(100));
    }
    let script = "Object.entries(spent).map(([name, time]) =>
        name.padEnd(40) + (time * 1e6 / COUNT / FRAMES).toFixed(0).padStart(6) + ' ns').join('\\n')";
    match ask(&servo, &view, script) {
        JSValue::String(lines) => println!("{lines}"),
        other => panic!("{other:?}"),
    }
}
