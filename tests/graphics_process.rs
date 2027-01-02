//! WebGL is in a process of its own, which is locked in and may crash. On Linux only, where the
//! test can look at the processes.

#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Its color changes, so that something is drawn all the time, with shaders.
const PAGE: &str = r#"<!DOCTYPE html><style>body { margin: 0 }</style>
<canvas width=300 height=200></canvas>
<script>
const draws = Number(location.hash.slice(1)) || 1;
let gl, blue, lost = 0, frames = 0;
function start() {
    const canvas = document.querySelector("canvas");
    const isOffscreen = location.search === "?offscreen";
    gl = (isOffscreen ? canvas.transferControlToOffscreen() : canvas).getContext("webgl");
    canvas.addEventListener("webglcontextlost", () => lost += 1);
    const program = gl.createProgram();
    const add = (type, source) => {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
    };
    add(gl.VERTEX_SHADER, `attribute vec2 a; void main() { gl_Position = vec4(a, 0, 1); }`);
    add(gl.FRAGMENT_SHADER,
        `precision mediump float; uniform float blue; void main() { gl_FragColor = vec4(1, 0, blue, 1); }`);
    gl.linkProgram(program);
    gl.useProgram(program);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    blue = gl.getUniformLocation(program, "blue");
}
start();
function draw() {
    frames += 1;
    if (gl && !gl.isContextLost()) {
        gl.scissor(0, 0, 1, 1);
        for (let i = 0; i < draws; i++) {
            // Only the last one covers the canvas.
            gl[i === draws - 1 ? "disable" : "enable"](gl.SCISSOR_TEST);
            gl.uniform1f(blue, (frames + i) % 2 ? 1 : 0.9);
            gl.drawArrays(gl.TRIANGLES, 0, 3);
        }
    }
    requestAnimationFrame(draw);
}
draw();
</script>"#;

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
        assert!(Instant::now() < deadline, "timed out: {what}");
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

#[test]
fn webgl_is_drawn_in_its_own_process() {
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
    let folder = std::env::temp_dir().join(format!("sanderling-shaders-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let shaders = folder.join("webgl-shaders");
    let servo = ServoBuilder::default()
        .opts(Opts {
            config_dir: Some(folder.clone()),
            hard_fail: false,
            multiprocess: true,
            ..Opts::default()
        })
        .build();
    let port = serve();
    let open = |host: &str, path: &str| {
        let url = Url::parse(&format!("http://{host}:{port}/{path}")).unwrap();
        WebViewBuilder::new(&servo, context.clone())
            .url(url)
            .build()
    };
    let is_red = |view: &WebView| {
        view.paint();
        let picture = context.read_to_image(servo::DeviceIntRect::from_size(
            servo::DeviceIntSize::new(300, 200),
        ));
        let pixel = picture.map(|picture| picture.get_pixel(150, 100).0);
        matches!(pixel, Some([255, 0, 229..=255, 255]))
    };

    // Without WebGL there is no such process.
    let plain = open("127.0.0.1", "plain");
    wait_until(&servo, "a plain page", || {
        ask(&servo, &plain, "document.body?.textContent === 'plain' ? 1 : 0") == Some(1.0)
    });
    assert!(graphics().is_empty());
    drop(plain);

    let first = open("127.0.0.1", "");
    wait_until(&servo, "a picture", || is_red(&first));
    let processes = graphics();
    let [process] = &processes[..] else {
        panic!("{processes:?}");
    };

    // The browser keeps what the driver has made of the shaders.
    wait_until(&servo, "the shaders", || shaders.exists());

    // It is locked in, and has the driver in the browser's place.
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    assert!(status.contains("Seccomp:\t2"), "{status}");
    let has_driver = |process: &str| {
        let maps = fs::read_to_string(format!("/proc/{process}/maps")).unwrap();
        maps.contains("libvulkan")
    };
    assert!(has_driver(process));
    assert!(!has_driver("self"));

    // After a crash the page hears that its drawings are gone, and can start again. More than once,
    // as it matters what was on its way just then.
    let mut processes = processes;
    for crash in 1..=12 {
        let killed = std::process::Command::new("kill")
            .args(["-9", &processes[0]])
            .status();
        assert!(killed.unwrap().success());
        let what = format!("the news of crash {crash}");
        wait_until(&servo, &what, || {
            ask(&servo, &first, "lost") == Some(crash.into())
        });
        let again = "document.querySelector('canvas').replaceWith(\
            Object.assign(document.createElement('canvas'), { width: 300, height: 200 })); start(); 1";
        assert_eq!(ask(&servo, &first, again), Some(1.0));
        // Every other time it ends before there is a picture.
        if crash % 2 == 0 {
            wait_until(&servo, "a picture after the crash", || is_red(&first));
        }
        let now = graphics();
        assert!(now.len() == 1 && now != processes, "{now:?}");
        processes = now;
    }
    wait_until(&servo, "a picture after all crashes", || is_red(&first));
    let now = processes;

    // So does a canvas that is drawn through an `OffscreenCanvas`.
    let offscreen = open("127.0.0.1", "?offscreen");
    wait_until(&servo, "a picture from an OffscreenCanvas", || {
        is_red(&offscreen)
    });
    drop(offscreen);

    // Another site has the same process. It ends some time after the last canvas.
    let second = open("localhost", "");
    wait_until(&servo, "the other site", || {
        ask(&servo, &second, "gl && frames > 5 ? 1 : 0") == Some(1.0)
    });
    assert_eq!(graphics(), now);
    drop((first, second));
    wait_until(&servo, "the end", || graphics().is_empty());

    // Whatever is in that file, the next process works.
    let kept = fs::read(&shaders).unwrap();
    for bytes in [&kept[..kept.len() / 2], &[7; 5000], &kept[..]] {
        fs::write(&shaders, bytes).unwrap();
        let view = open("127.0.0.1", "");
        wait_until(&servo, "a picture with these shaders", || is_red(&view));
        drop(view);
        wait_until(&servo, "the end", || graphics().is_empty());
    }
    fs::remove_dir_all(folder).unwrap();

    // It gives back what many draws have taken, also if they come faster than it can draw.
    let view = open("127.0.0.1", "#5000");
    let drawn = |frames: u32| {
        let script = format!("gl && frames > {frames} ? 1 : 0");
        wait_until(&servo, "many draws", || {
            view.paint();
            ask(&servo, &view, &script) == Some(1.0)
        });
        let [process] = &graphics()[..] else {
            panic!("no process");
        };
        let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
        let line = status.lines().find_map(|line| line.strip_prefix("RssAnon:"));
        let size = line.and_then(|line| line.split_whitespace().next()?.parse::<i64>().ok());
        size.unwrap() / 1024
    };
    let (before, after) = (drawn(20), drawn(120));
    println!("{before} MB after 20 frames, {after} MB after 120");
    // Half a million draws.
    assert!(after - before < 40, "{before} MB, then {after} MB");

    // The browser also ends if that process does nothing any more.
    let processes = graphics();
    let stopped = std::process::Command::new("kill")
        .args(["-STOP", &processes[0]])
        .status();
    assert!(stopped.unwrap().success());
    drop(view);
    drop(servo);
    assert!(graphics().is_empty());
}
