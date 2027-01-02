//! Draws with the graphics card in a process that is locked in, as the browser's process with WebGL
//! is. Needs a driver, and says how the picture would leave the process.

use std::time::{Duration, Instant};
use std::{env, fs, thread};

use sanderling_picture::{Chain, Exporter, Memory};

const INSIDE: &str = "SANDERLING_TEST_INSIDE";

fn device() -> (wgpu::Device, wgpu::Queue) {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = sanderling_picture::BACKEND;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    pollster::block_on(adapter.request_device(&Default::default())).unwrap()
}

fn fill(device: &wgpu::Device, queue: &wgpu::Queue, picture: &wgpu::Texture) {
    let view = picture.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::RED),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    queue.submit([encoder.finish()]);
}

/// Does nothing unless the other test has started it.
#[test]
fn inside() {
    if env::var_os(INSIDE).is_none() {
        return;
    }
    #[cfg(unix)]
    if env::var_os("SANDERLING_TEST_OPEN").is_none() {
        sanderling_sandbox::confine(sanderling_sandbox::Kind::Graphics).unwrap();
    }
    let (device, queue) = device();
    eprintln!("opened the graphics card");
    let mut chain = Chain::new(&Exporter::new(&device, &queue));
    for _ in 0..3 {
        fill(&device, &queue, &chain.next([640, 480]).unwrap());
        let sent = chain.hand_over().unwrap().wait_and_pack().unwrap();
        eprintln!("DRAWN, {}", match sent.memory {
            Memory::Copied(_) => "copied",
            _ => "shared",
        });
    }
}

#[test]
fn draws_when_locked_in() {
    if env::var_os(INSIDE).is_some() {
        return;
    }
    let report = env::temp_dir().join(format!("sanderling-drawn-{}", std::process::id()));
    // SAFETY: the other test does not read it, and nothing else runs.
    unsafe { env::set_var("SANDERLING_PAGE_ERRORS", &report) };
    let program = env::current_exe().unwrap();
    let arguments = ["inside", "--exact", "--test-threads=1", "--nocapture"];
    let mut variables = vec![(INSIDE.into(), "1".into()), ("RUST_BACKTRACE".into(), "1".into())];
    // To compare with, when it does not work.
    if let Some(value) = env::var_os("SANDERLING_TEST_OPEN") {
        variables.push(("SANDERLING_TEST_OPEN".into(), value));
    }
    let output = sanderling_sandbox::error_output();
    #[cfg(windows)]
    for (file, error) in sanderling_sandbox::open_vulkan_drivers() {
        println!("{}: {error}", file.display());
    }
    #[cfg(windows)]
    let _child = sanderling_sandbox::spawn(
        &program,
        &arguments,
        &variables,
        &[],
        output,
        sanderling_sandbox::Policy::for_graphics(),
        |_| Ok(()),
    )
    .unwrap();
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
    let text = loop {
        let text = fs::read(&report).unwrap_or_default();
        let text = String::from_utf8_lossy(&text).into_owned();
        let is_over = text.matches("DRAWN").count() == 3 || text.contains("panicked");
        if is_over || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(100));
    };
    println!("{text}");
    // What it waits for.
    #[cfg(target_os = "macos")]
    if text.matches("DRAWN").count() != 3 {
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
    assert_eq!(text.matches("DRAWN").count(), 3);
}
