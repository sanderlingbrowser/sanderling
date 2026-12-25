//! Pictures on their way from Vulkan to OpenGL, on lavapipe and llvmpipe.

#[path = "../examples/context/mod.rs"]
mod context;

use context::{Gpu, Outcome, Painter, Plan, draw_one, run};
use sanderling_picture::{Chain, Exporter};

fn sizes(frame: u32) -> [u32; 2] {
    let step = frame / 7;
    [1 + step * 37 % 700, 1 + step * 91 % 500]
}

fn go(exporter: impl Fn(&Gpu) -> Exporter, give_up_at: Option<u32>, copied: bool) {
    let gpu = Gpu::new().unwrap();
    let exporter = exporter(&gpu);
    let mut painter = Painter::new().unwrap();
    for in_turn in [true, false] {
        let plan = Plan {
            frames: 400,
            size: sizes,
            in_turn,
            give_up_at,
        };
        let Outcome { copied: did, .. } = run(&gpu, &exporter, &mut painter, plan).unwrap();
        assert_eq!(did, copied);
    }
    painter.importer.clear();
}

/// Whether sharing works here at all; elsewhere the tests of it would only test copies.
fn can_share(gpu: &Gpu) -> bool {
    let painter = Painter::new().unwrap();
    let obstacle = painter.importer.obstacle(&gpu.exporter());
    if let Some(reason) = &obstacle {
        eprintln!("not sharing: {reason}");
    }
    obstacle.is_none() && !gpu.exporter().copies()
}

#[test]
fn shared() {
    let copied = !can_share(&Gpu::new().unwrap());
    go(Gpu::exporter, None, copied);
}

#[test]
fn copied() {
    let exporter = |gpu: &Gpu| {
        let exporter = gpu.exporter();
        exporter.use_copies();
        exporter
    };
    go(exporter, None, true);
}

#[test]
fn gives_up_half_way() {
    go(Gpu::exporter, Some(200), true);
}

/// A page that draws once must not stay blank when sharing turns out not to work.
#[test]
fn a_single_picture_survives_giving_up() {
    let gpu = Gpu::new().unwrap();
    let exporter = gpu.exporter();
    let mut painter = Painter::new().unwrap();
    let mut chain = Chain::new(&exporter);
    let front = chain.front();
    assert!(painter.paint(&front).unwrap().is_none());
    draw_one(&gpu, &mut chain, [100, 50], 9);
    exporter.use_copies();
    assert_eq!(painter.paint(&front).unwrap().unwrap().0, 9);
}

#[test]
fn any_order_of_drops() {
    let gpu = Gpu::new().unwrap();
    for copies in [false, true] {
        let exporter = gpu.exporter();
        if copies {
            exporter.use_copies();
        }
        // The chain goes while the painter has its picture.
        let mut painter = Painter::new().unwrap();
        let mut chain = Chain::new(&exporter);
        let front = chain.front();
        draw_one(&gpu, &mut chain, [64, 64], 1);
        assert!(painter.importer.lock(&front).is_some());
        drop(chain);
        painter.importer.unlock(&front);
        assert_eq!(painter.paint(&front).unwrap().unwrap().0, 1);
        // Too many unlocks do nothing.
        painter.importer.unlock(&front);
        drop(front);
        painter.importer.clean();

        // The painter goes while it has a picture. Another one takes over.
        let mut chain = Chain::new(&exporter);
        let front = chain.front();
        draw_one(&gpu, &mut chain, [64, 64], 1);
        assert!(painter.importer.lock(&front).is_some());
        drop(painter);
        for frame in 2..12 {
            draw_one(&gpu, &mut chain, [64, 64], frame);
        }
        let mut painter = Painter::new().unwrap();
        assert_eq!(painter.paint(&front).unwrap().unwrap().0, 11);

        // A picture that is held stays as it is, however much is drawn, and in whatever size.
        assert!(painter.importer.lock(&front).is_some());
        for frame in 12..40 {
            draw_one(&gpu, &mut chain, [64 + frame / 10, 64], frame);
        }
        assert_eq!(painter.paint(&front).unwrap().unwrap().0, 11);
        painter.importer.unlock(&front);
        assert_eq!(painter.paint(&front).unwrap().unwrap().0, 39);
    }
}

#[test]
fn impossible_sizes() {
    let gpu = Gpu::new().unwrap();
    let mut chain = Chain::new(&gpu.exporter());
    for size in [[0, 5], [5, 0], [u32::MAX, 1], [1 << 20, 1 << 20]] {
        assert!(chain.next(size).is_none());
    }
    chain.publish();
    assert!(chain.next([5, 5]).is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn old_pictures_are_freed() {
    /// Exported memory of lavapipe is shared memory. In kB.
    fn shared_memory() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix("RssShmem:"));
        line.unwrap()
            .trim()
            .trim_end_matches(" kB")
            .parse()
            .unwrap()
    }
    let gpu = Gpu::new().unwrap();
    let mut painter = Painter::new().unwrap();
    let mut chain = Chain::new(&gpu.exporter());
    let front = chain.front();
    let mut paint = |frame: u32| {
        draw_one(&gpu, &mut chain, [1500 + frame % 50, 1000], frame);
        painter.paint(&front).unwrap().unwrap();
    };
    (1..10).for_each(&mut paint);
    let before = shared_memory();
    (10..80).for_each(&mut paint);
    let after = shared_memory();
    eprintln!("{before} kB, then {after} kB");
    // 6 MB each: a leak would add 420 MB.
    assert!(after < before + 60_000, "{before} kB became {after} kB");
}
