//! Writes pictures as raw RGBA to the standard output:
//! `film FIGURE.txt SIZE SECONDS FRAMES_PER_SECOND act [act ...]`

use std::io::Write;
use std::time::Instant;

use sanderling_sculpt::{
    Act, CHARACTERS, COMMON_MOVES, Easel, MOVES, Pose, Scene, Sculpture,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (size, seconds, rate): (usize, f32, f32) =
        (args[2].parse().unwrap(), args[3].parse().unwrap(), args[4].parse().unwrap());
    let acts: Vec<Act> = args[5..].iter().map(|a| Act::named(a).expect("an act")).collect();
    let start = Instant::now();
    let figure = if args[1].ends_with(".cast") { cast(&args[1]) } else { written(&args[1]) };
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
    let mut way = 0.0;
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
        way += pose.acts[Act::Run as usize] * figure.speed() / rate;
        pose.way = way;
        // Several moments in one picture, as a camera sees them, for films only.
        let blur: usize = std::env::var("BLUR").map_or(1, |d| d.parse().unwrap());
        let mut sum = vec![0u32; if blur > 1 { pixels.len() } else { 0 }];
        for i in 1..blur {
            let later = i as f32 / blur as f32 * 0.6 / rate;
            let mut pose = pose.clone().at(time + later);
            pose.way += pose.acts[Act::Run as usize] * figure.speed() * later;
            figure.draw(&mut easel, &mut pixels, size, size, &pose);
            sum.iter_mut().zip(&pixels).for_each(|(s, p)| *s += *p as u32);
        }
        let start = Instant::now();
        figure.draw(&mut easel, &mut pixels, size, size, &pose);
        for (s, p) in sum.iter().zip(&mut pixels) {
            *p = ((s + *p as u32) / blur as u32) as u8;
        }
        times.push(start.elapsed().as_secs_f32() * 1000.0);
        out.write_all(&pixels).unwrap();
    }
    times.sort_by(f32::total_cmp);
    eprintln!("{:.2} ms a picture (middle of {count})", times[count / 2]);
}

fn written(path: &str) -> Sculpture {
    let mut text = std::fs::read_to_string(path).unwrap();
    match std::env::var("CHARACTER") {
        Ok(name) => {
            let (_, own) = CHARACTERS.iter().find(|c| c.0 == name).expect("a character");
            text.push_str(COMMON_MOVES);
            text.push_str(own);
        },
        Err(_) => text.push_str(MOVES),
    }
    let scene = Scene::parse(&text).unwrap_or_else(|e| panic!("{e}"));
    Sculpture::new(scene, std::env::var("DETAIL").map_or(96, |d| d.parse().unwrap()))
}

/// How many corners and triangles; place, color and place in the picture of each corner; the
/// triangles; the picture.
fn cast(path: &str) -> Sculpture {
    let bytes = std::fs::read(path).unwrap();
    let words = bytes.as_chunks::<4>().0;
    let n = u32::from_le_bytes(words[0]) as usize;
    let (corners, triangles) = words[2..].split_at(n * 9);
    let corners: Vec<[f32; 9]> =
        corners.as_chunks::<9>().0.iter().map(|c| c.map(f32::from_le_bytes)).collect();
    let (triangles, photo) = triangles.split_at(u32::from_le_bytes(words[1]) as usize * 3);
    let photo = photo.as_flattened().as_chunks::<3>().0.to_vec();
    let triangles: Vec<[u32; 3]> =
        triangles.as_chunks::<3>().0.iter().map(|t| t.map(u32::from_le_bytes)).collect();
    let at: Vec<_> = corners.iter().map(|c| [c[0], c[1], c[2]]).collect();
    let colors: Vec<_> = corners.iter().map(|c| [c[3], c[4], c[5]]).collect();
    let seen: Vec<_> = corners.iter().map(|c| [c[6], c[7], c[8]]).collect();
    Sculpture::cast_seen(&at, &colors, &triangles, &seen, photo).expect("a figure")
}
