//! `imagine FOLDER OUT SEED WISH [WISH ...]` writes OUT-00.fig, OUT-01.fig and so on.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use sanderling_imagine::Imagination;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let start = Instant::now();
    let imagination = Imagination::open(Path::new(&args[1])).expect("the models");
    eprintln!("open {:.1?}", start.elapsed());
    for (i, wish) in args[4..].iter().enumerate() {
        let start = Instant::now();
        let mut picture = None;
        let made = imagination.figure(wish, args[3].parse().unwrap(), 0.0, &AtomicBool::new(false), |v| {
            if v >= 0.4 && picture.is_none() {
                picture = Some(start.elapsed());
            }
        });
        match made {
            Ok(figure) => {
                let bytes = figure.bytes();
                eprintln!(
                    "{wish}: picture {:.1?}, all {:.1?}, {} KB",
                    picture.unwrap_or_default(),
                    start.elapsed(),
                    bytes.len() / 1000
                );
                std::fs::write(format!("{}-{i:02}.fig", args[2]), bytes).unwrap();
            },
            Err(e) => eprintln!("{wish}: {e:?}"),
        }
    }
}
