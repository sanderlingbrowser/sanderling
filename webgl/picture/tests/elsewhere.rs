//! Pictures for a painter in another process. Here both sides are in one, without OpenGL.

#![cfg(not(target_os = "macos"))]

use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_picture::{Chain, Exporter, Front, Memory, Reply};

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

#[test]
fn the_painter_follows() {
    let (device, queue) = device();
    let exporter = Exporter::new(&device, &queue);
    let can_share = !exporter.copies();
    let mut chain = Chain::new(&exporter);
    let there = chain.front();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let told = replies.clone();
    let here = Front::elsewhere(move |reply| told.lock().unwrap().push(reply));

    let mut kinds = Vec::new();
    for _ in 0..6 {
        fill(&device, &queue, &chain.next([64, 32]).unwrap());
        let sent = chain.hand_over().unwrap().wait_and_pack().unwrap();
        kinds.push(match sent.memory {
            Memory::Known => 'k',
            Memory::Shared(_) => 's',
            Memory::Copied(_) => 'c',
        });
        here.receive(sent);
        for reply in replies.lock().unwrap().drain(..) {
            assert!(there.answer(reply).is_none());
        }
    }
    if can_share {
        // Two are enough while nobody looks at them, and each is sent once.
        assert_eq!(kinds, ['s', 's', 'k', 'k', 'k', 'k']);
    }
    assert!(here.alive().len() <= 3, "{:?}", here.alive());

    // The newest one is sent again when the painter cannot open it.
    let again = there.answer(Reply::UseCopies).unwrap();
    assert!(matches!(&again.memory, Memory::Copied(copied)
        if (*copied.bytes).as_ref().len() >= 64 * 32 * 4));
    here.receive(again);

    // With no reply, the other side does not go on for ever.
    if can_share {
        let mut chain = Chain::new(&Exporter::new(&device, &queue));
        let count = (0..20)
            .map_while(|_| {
                fill(&device, &queue, &chain.next([64, 32])?);
                chain.hand_over()?.wait_and_pack()
            })
            .count();
        assert_eq!(count, 8);
    }
}

/// A painter that is slow to let go of pictures holds the page back, and gets all of its frames.
#[test]
fn a_slow_painter_holds_the_page_back() {
    let (device, queue) = device();
    let exporter = Exporter::new(&device, &queue);
    let mut chain = Chain::new(&exporter);
    let there = chain.front();
    let (tell, told) = mpsc::channel::<(Instant, Reply)>();
    let here = Front::elsewhere(move |reply| _ = tell.send((Instant::now(), reply)));
    let painter = thread::spawn(move || {
        for (since, reply) in told {
            // Later than it takes to draw many frames.
            thread::sleep((since + Duration::from_millis(100)).saturating_duration_since(Instant::now()));
            there.answer(reply);
        }
    });
    for frame in 0..40 {
        chain.wait_for_room();
        let picture = chain.next([64, 32]).unwrap_or_else(|| panic!("no picture for {frame}"));
        fill(&device, &queue, &picture);
        here.receive(chain.hand_over().unwrap().wait_and_pack().unwrap());
    }
    drop(here);
    painter.join().unwrap();
}

/// Where shared pictures do not get to the painter, or no answer comes back, they are copied.
#[test]
fn without_answers_pictures_are_copied() {
    let (device, queue) = device();
    let exporter = Exporter::new(&device, &queue);
    let mut chain = Chain::new(&exporter);
    let mut is_copied = false;
    for _ in 0..20 {
        chain.wait_for_room();
        let Some(picture) = chain.next([64, 32]) else {
            continue;
        };
        fill(&device, &queue, &picture);
        let sent = chain.hand_over().unwrap().wait_and_pack().unwrap();
        is_copied = matches!(sent.memory, Memory::Copied(_));
    }
    assert!(is_copied);
}
