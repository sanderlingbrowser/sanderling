//! Draws files with figures into a sheet of raw RGBA: `sheet SIZE COLUMNS a.txt [b.txt ...]`.
//! What cannot be read stays empty, and its error goes to the standard error.

use std::io::Write;

use sanderling_sculpt::{Easel, MOVES, Pose, Scene, Sculpture, mend};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (size, columns): (usize, usize) = (args[1].parse().unwrap(), args[2].parse().unwrap());
    let heading: f32 = std::env::var("HEADING").map_or(0.0, |d| d.parse().unwrap());
    let files = &args[3..];
    let mut sheet = vec![0u8; size * columns * size * files.len().div_ceil(columns) * 4];
    let draw = |file: &String| {
        let mut pixels = vec![0; size * size * 4];
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let Some((text, gone)) = mend(&text) else {
            eprintln!("{file}: nothing left");
            return pixels;
        };
        if gone > 0 {
            eprintln!("{file}: {gone} lines left out");
        }
        let ground =
            if text.contains("\nground ") { "" } else { "\ncolor floor_ #cfc8be\nground floor_ 1.6\n" };
        match Scene::parse(&(text + ground + MOVES)) {
            Ok(scene) => Sculpture::new(scene, 110).draw(
                &mut Easel::default(),
                &mut pixels,
                size,
                size,
                &Pose { heading, time: 1.0, ..Pose::default() },
            ),
            Err(e) => eprintln!("{file}: {e}"),
        }
        pixels
    };
    for (n, four) in files.chunks(4).enumerate() {
        let pictures: Vec<_> = std::thread::scope(|s| {
            let all: Vec<_> = four.iter().map(|f| s.spawn(|| draw(f))).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for (i, picture) in pictures.iter().enumerate() {
            let i = n * 4 + i;
            for y in 0..size {
                let to = ((i / columns * size + y) * columns * size + i % columns * size) * 4;
                sheet[to..to + size * 4].copy_from_slice(&picture[y * size * 4..][..size * 4]);
            }
        }
    }
    std::io::stdout().lock().write_all(&sheet).unwrap();
}
