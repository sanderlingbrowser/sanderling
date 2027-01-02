//! Writes pictures as raw RGBA to the standard output:
//! `film FIGURE.fig SIZE SECONDS FRAMES_PER_SECOND act [act ...]`

use std::io::Write;
use std::time::Instant;

use sanderling_imagine::Figure;
use sanderling_sculpt::{Act, Easel, Pose};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (size, seconds, rate): (usize, f32, f32) =
        (args[2].parse().unwrap(), args[3].parse().unwrap(), args[4].parse().unwrap());
    let acts: Vec<Act> = args[5..].iter().map(|a| Act::named(a).expect("an act")).collect();
    let start = Instant::now();
    let figure = Figure::read(&std::fs::read(&args[1]).unwrap()).unwrap().sculpture().unwrap();
    eprintln!(
        "made in {:.1} ms, {} triangles, {} KB",
        start.elapsed().as_secs_f32() * 1000.0,
        figure.triangles(),
        figure.bytes() / 1024
    );
    let heading: f32 = std::env::var("HEADING").map_or(0.0, |d| d.parse().unwrap());
    let mut easel = Easel::default();
    let mut pixels = vec![0; size * size * 4];
    let mut out = std::io::stdout().lock();
    let count = (seconds * rate).max(1.0) as usize;
    let each = seconds / acts.len() as f32;
    let mut times = Vec::new();
    for frame in 0..count {
        let time = frame as f32 / rate;
        let now = ((time / each) as usize).min(acts.len() - 1);
        let share = ((time - now as f32 * each) / 0.45).clamp(0.0, 1.0);
        let share = share * share * (3.0 - 2.0 * share);
        let mut pose =
            Pose::default().turning(acts[now.max(1) - 1], acts[now], share).at(time);
        if now == 0 {
            pose = Pose::doing(acts[0], time);
        }
        pose.heading = heading;
        let start = Instant::now();
        figure.draw(&mut easel, &mut pixels, size, size, &pose);
        times.push(start.elapsed().as_secs_f32() * 1000.0);
        out.write_all(&pixels).unwrap();
    }
    times.sort_by(f32::total_cmp);
    eprintln!("{:.2} ms a picture (middle of {count})", times[count / 2]);
}
