//! Tries on this computer whether pictures get from Vulkan to OpenGL. Shows no window; prints
//! what it finds, and writes the same into a file next to itself.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod context;

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use context::{Gpu, Painter, Plan, run};
use glow::HasContext;

const LONGEST: Duration = Duration::from_secs(60);

static LOG: OnceLock<Mutex<Option<File>>> = OnceLock::new();

fn say(text: impl AsRef<str>) {
    let file = LOG.get_or_init(|| {
        let program = std::env::current_exe().ok();
        Mutex::new(program.and_then(|path| File::create(path.with_extension("txt")).ok()))
    });
    let mut file = file.lock().unwrap_or_else(|error| error.into_inner());
    // There may be nowhere to print to.
    let _ = writeln!(std::io::stdout(), "{}", text.as_ref());
    if let Some(file) = file.as_mut() {
        let _ = writeln!(file, "{}", text.as_ref()).and_then(|()| file.flush());
    }
}

fn end(result: Result<(), String>) -> ! {
    match &result {
        Ok(()) => say("PASS"),
        Err(reason) => say(format!("FAIL {reason}")),
    }
    std::process::exit(result.is_err().into());
}

fn main() {
    std::panic::set_hook(Box::new(|panic| end(Err(format!("panic: {panic}")))));
    std::thread::spawn(|| {
        std::thread::sleep(LONGEST);
        end(Err("still not done after 60 seconds".into()));
    });
    end(test());
}

fn test() -> Result<(), String> {
    let mut painter = Painter::new()?;
    let gl = painter.gl.clone();
    for (name, parameter) in [
        ("vendor", glow::VENDOR),
        ("renderer", glow::RENDERER),
        ("version", glow::VERSION),
    ] {
        let value = unsafe { gl.get_parameter_string(parameter) };
        say(format!("OpenGL {name}: {value}"));
    }
    for extension in [
        "GL_EXT_memory_object",
        "GL_EXT_memory_object_win32",
        "GL_EXT_memory_object_fd",
        "GL_EXT_semaphore",
        "GL_EXT_semaphore_win32",
        "GL_EXT_semaphore_fd",
    ] {
        let has = gl.supported_extensions().contains(extension);
        say(format!("{extension}: {}", if has { "yes" } else { "no" }));
    }
    let gpu = Gpu::new()?;
    let info = gpu.adapter.get_info();
    say(format!(
        "Vulkan: {} ({}, {})",
        info.name, info.driver, info.driver_info
    ));

    let exporter = gpu.exporter();
    let mut obstacle = painter.importer.obstacle(&exporter);
    if exporter.copies() {
        obstacle.get_or_insert("Vulkan cannot export, or copies are forced".into());
    }
    match &obstacle {
        None => say("Same graphics card and driver on both sides: yes"),
        Some(reason) => say(format!("Sharing is impossible: {reason}")),
    }

    let mut failure = None;
    for way in ["shared", "copied"] {
        let exporter = gpu.exporter();
        if way == "copied" {
            exporter.use_copies();
        } else if obstacle.is_some() {
            continue;
        }
        for (kind, plan) in [
            (
                "in turn, 1920x1080",
                Plan {
                    frames: 600,
                    size: |_| [1920, 1080],
                    in_turn: true,
                    give_up_at: None,
                },
            ),
            (
                "freely, with changes of size",
                Plan {
                    frames: 600,
                    size: |frame| {
                        let step = frame / 20;
                        [1 + step * 371 % 1900, 1 + step * 291 % 1000]
                    },
                    in_turn: false,
                    give_up_at: None,
                },
            ),
        ] {
            let start = Instant::now();
            match run(&gpu, &exporter, &mut painter, plan) {
                Ok(outcome) if outcome.copied == (way == "copied") => say(format!(
                    "{way}, {kind}: ok in {:.1} s\n  draw and publish: {}\n  lock and unlock:  {}",
                    start.elapsed().as_secs_f32(),
                    summary(outcome.draw),
                    summary(outcome.paint),
                )),
                Ok(_) => {
                    let reason = format!("{way}, {kind}: OpenGL refused; pictures were copied");
                    say(&reason);
                    failure.get_or_insert(reason);
                }
                Err(error) => {
                    let reason = format!("{way}, {kind}: {error}");
                    say(&reason);
                    failure.get_or_insert(reason);
                }
            }
        }
    }
    painter.importer.clear();
    match (failure, obstacle) {
        (Some(reason), _) => Err(reason),
        (None, Some(reason)) => Err(format!("copying works, sharing does not: {reason}")),
        (None, None) => Ok(()),
    }
}

fn summary(mut times: Vec<Duration>) -> String {
    times.sort();
    let at = |part: usize| {
        let time = times.get((times.len() * part / 100).min(times.len().saturating_sub(1)));
        time.map_or(0.0, |time| time.as_secs_f64() * 1000.0)
    };
    format!(
        "median {:.3} ms, 95% below {:.3} ms, longest {:.3} ms ({} pictures)",
        at(50),
        at(95),
        at(100),
        times.len()
    )
}
