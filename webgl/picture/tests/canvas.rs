//! Pictures that OpenGL draws in a process that is locked in as the one that draws pages is. Here
//! the painter is there too, with an OpenGL context of its own.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use glow::HasContext;
use sanderling_picture::surfaceless::{self, Context};
use sanderling_picture::{Front, Memory};

const INSIDE: &str = "SANDERLING_TEST_INSIDE";
const FRAMES: u8 = 12;

fn opengl() -> (Context, glow::Context) {
    let context = Context::new().unwrap();
    // SAFETY: the context is current.
    let gl = unsafe { glow::Context::from_loader_function(|name| context.load(name)) };
    (context, gl)
}

/// Does nothing unless the other test has started it.
#[test]
fn inside() {
    if env::var_os(INSIDE).is_none() {
        return;
    }
    #[cfg(unix)]
    if env::var_os("SANDERLING_TEST_OPEN").is_none() {
        sanderling_sandbox::confine(sanderling_sandbox::Kind::Drawing).unwrap();
    }
    // At the same time, as in the browser.
    let exporters = thread::spawn(surfaceless::exporters);
    let (painting, painter) = opengl();
    eprintln!("opened OpenGL");
    // SAFETY: the context is current.
    let version = unsafe {
        let [name, version] =
            [glow::RENDERER, glow::VERSION].map(|which| painter.get_parameter_string(which));
        format!("{name}, {version}")
    };
    eprintln!("{version}");
    let mut importer = surfaceless::importer(&painting);
    let (drawing, gl) = opengl();
    let exporters = exporters.join().unwrap();
    eprintln!("opened {} graphics cards", exporters.len());
    let mut canvas = surfaceless::canvas(&drawing, exporters).unwrap();
    let there = canvas.front();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let told = replies.clone();
    let here = Front::elsewhere(move |reply| told.lock().unwrap().push(reply));

    for frame in 1..=FRAMES {
        let [width, height] = if frame < 7 { [300, 200] } else { [640, 480] };
        drawing.make_current();
        assert!(canvas.begin([width, height]).unwrap().is_some());
        // SAFETY: the context is current.
        unsafe {
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(0, 0, 10, 10);
            gl.clear_color(f32::from(frame) / 255.0, 1.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.disable(glow::SCISSOR_TEST);
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        let sent = canvas.end().unwrap();
        let way = if let Memory::Copied(_) = sent.memory { "copied" } else { "shared" };
        here.receive(sent);

        painting.make_current();
        let [width, height] = [width, height].map(|side| side as i32);
        let mut pixels = [[0; 4]; 2];
        // SAFETY: the context is current, and the pixels have room for one each.
        unsafe {
            let screen = painter.create_renderbuffer().unwrap();
            painter.bind_renderbuffer(glow::RENDERBUFFER, Some(screen));
            painter.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width, height);
            let framebuffer = painter.create_framebuffer().unwrap();
            painter.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            let (place, kind) = (glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER);
            painter.framebuffer_renderbuffer(glow::FRAMEBUFFER, place, kind, Some(screen));
            assert!(importer.show(&here, height));
            for (pixel, at) in pixels.iter_mut().zip([[5, 5], [50, 50]]) {
                let into = glow::PixelPackData::Slice(Some(pixel));
                painter.read_pixels(at[0], at[1], 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, into);
            }
            painter.delete_framebuffer(framebuffer);
            painter.delete_renderbuffer(screen);
            assert_eq!(painter.get_error(), glow::NO_ERROR);
        }
        assert_eq!(pixels, [[frame, 255, 0, 255], [0, 0, 0, 255]]);
        for reply in replies.lock().unwrap().drain(..) {
            if let Some(there) = &there {
                there.answer(reply);
            }
        }
        eprintln!("SEEN, {way}");
    }
}

#[test]
fn the_painter_sees_what_opengl_draws() {
    if env::var_os(INSIDE).is_some() {
        return;
    }
    let report = env::temp_dir().join(format!("sanderling-seen-{}", std::process::id()));
    // SAFETY: the other test does not read it, and nothing else runs.
    unsafe { env::set_var("SANDERLING_PAGE_ERRORS", &report) };
    let program = env::current_exe().unwrap();
    let arguments = ["inside", "--exact", "--test-threads=1", "--nocapture"];
    let mut variables = vec![(INSIDE.into(), "1".into()), ("RUST_BACKTRACE".into(), "1".into())];
    // To compare with, when it does not work.
    let is_open = env::var_os("SANDERLING_TEST_OPEN");
    if let Some(value) = &is_open {
        variables.push(("SANDERLING_TEST_OPEN".into(), value.clone()));
    }
    // Which driver to use, for computers without a graphics card.
    let driver = env::var_os("GALLIUM_DRIVER");
    variables.extend(driver.map(|driver| ("GALLIUM_DRIVER".into(), driver)));
    let output = sanderling_sandbox::error_output();
    #[cfg(windows)]
    let _child = {
        let mut policy = sanderling_sandbox::Policy::for_graphics();
        policy.confined = is_open.is_none();
        let start = |_: &_| Ok(());
        sanderling_sandbox::spawn(&program, &arguments, &variables, &[], output, policy, start)
            .unwrap()
    };
    #[cfg(target_os = "macos")]
    let _child = sanderling_sandbox::spawn(&program, &arguments, &variables, output).unwrap();
    #[cfg(target_os = "linux")]
    let mut child = std::process::Command::new(&program)
        .args(arguments)
        .envs::<_, std::ffi::OsString, std::ffi::OsString>(variables)
        .stderr(output.unwrap().try_clone_to_owned().unwrap())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    let count = |text: &str| text.matches("SEEN").count() == usize::from(FRAMES);
    let text = loop {
        let text = fs::read(&report).unwrap_or_default();
        let text = String::from_utf8_lossy(&text).into_owned();
        if count(&text) || text.contains("panicked") || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(100));
    };
    println!("{text}");
    // What it waits for.
    #[cfg(target_os = "macos")]
    if !count(&text) {
        let number = _child.id().to_string();
        let output = std::process::Command::new("/usr/bin/sample")
            .args([number.as_str(), "1", "-mayDie"])
            .output()
            .unwrap();
        println!("{}", String::from_utf8_lossy(&output.stdout));
    }
    #[cfg(target_os = "linux")]
    child.wait().unwrap();
    let _ = fs::remove_file(&report);
    assert!(count(&text));
}
