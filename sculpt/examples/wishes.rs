//! Draws one wish after another into a sheet of raw RGBA on the standard output:
//! `wishes SIZE COLUMNS "a blue cat" ["a fox with a scarf" ...]`

use std::io::Write;

use sanderling_sculpt::{Easel, MOVES, Pose, Scene, Sculpture, wish};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (size, columns): (usize, usize) = (args[1].parse().unwrap(), args[2].parse().unwrap());
    let rows = (args.len() - 3).div_ceil(columns);
    let mut sheet = vec![0u8; size * columns * size * rows * 4];
    let pictures: Vec<Vec<u8>> = std::thread::scope(|s| {
        let all: Vec<_> = args[3..]
            .iter()
            .map(|text| {
                s.spawn(move || {
                    let mut pixels = vec![0; size * size * 4];
                    let Some(w) = wish(text) else {
                        eprintln!("{text}: nothing known");
                        return pixels;
                    };
                    let scene = Scene::parse(&(w.scene.clone() + MOVES)).unwrap_or_else(|e| {
                        panic!("{text}: {e}: {:?}", w.scene.lines().nth(e.line.max(1) - 1))
                    });
                    eprintln!("{text}: {} bytes, {:?}, missed {:?}", w.scene.len(), w.act, w.missed);
                    Sculpture::new(scene, 110).draw(
                        &mut Easel::default(), &mut pixels, size, size, &Pose::doing(w.act, 1.0),
                    );
                    pixels
                })
            })
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    for (i, picture) in pictures.iter().enumerate() {
        for y in 0..size {
            let to = ((i / columns * size + y) * columns * size + i % columns * size) * 4;
            sheet[to..to + size * 4].copy_from_slice(&picture[y * size * 4..(y + 1) * size * 4]);
        }
    }
    std::io::stdout().lock().write_all(&sheet).unwrap();
}
