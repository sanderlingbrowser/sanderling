//! `eye FOLDER FILE...`: how likely raw RGB squares are for adults only.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use sanderling_imagine::Imagination;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let imagination = Imagination::open(Path::new(&args[1])).expect("the models");
    for file in &args[2..] {
        let picture: Vec<f32> =
            std::fs::read(file).unwrap().iter().map(|v| *v as f32 / 255.0).collect();
        println!("{file} {:.4}", imagination.adult(&picture, &AtomicBool::new(false)).unwrap());
    }
}
