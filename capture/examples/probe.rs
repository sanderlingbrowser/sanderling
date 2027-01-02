//! Lists cameras, microphones, speakers, screens and windows. It opens one only if told to:
//!
//! `probe` lists devices. `probe sources` lists what can be shared.
//! `probe camera ID | microphone ID | screen ID [SECONDS [FILE [WIDTHxHEIGHT]]]` opens that one,
//! says how it goes, and keeps the last picture as a PPM file if there is a name for one. `-` as
//! the id is for whatever the system uses if nothing is chosen.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sanderling_capture::*;

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(|word| &**word).collect();
    let seconds = words
        .get(2)
        .and_then(|word| word.parse().ok())
        .unwrap_or(3.0);
    let size = words.get(4).and_then(|word| word.split_once('x'));
    let side = |side: Option<&str>, usual| side.and_then(|side| side.parse().ok()).unwrap_or(usual);
    let wish = Wish {
        width: side(size.map(|size| size.0), 1280),
        height: side(size.map(|size| size.1), 720),
        frame_rate: 30.0,
    };
    let chosen = words.get(1).copied().filter(|id| *id != "-");
    let last = Arc::new(Mutex::new(None));
    let (count, start) = (Arc::new(Mutex::new(0u32)), Instant::now());
    let on_picture = {
        let (last, count) = (last.clone(), count.clone());
        move |picture: Picture| {
            let mut count = count.lock().unwrap();
            if *count == 0 {
                println!("first picture after {:?}: {picture:?}", start.elapsed());
            }
            *count += 1;
            *last.lock().unwrap() = Some(picture);
        }
    };
    let on_end = |problem| println!("ended: {problem}");
    let result: Result<Box<dyn Send>, Problem> = match words[..] {
        [] => {
            for access in [Access::Camera, Access::Microphone, Access::Screen] {
                println!("{access:?}: {:?}", permission(access));
            }
            devices().iter().for_each(|device| println!("{device:?}"));
            return;
        }
        ["sources"] => {
            match sources(true) {
                Ok(sources) => sources.iter().for_each(|source| println!("{source:?}")),
                Err(problem) => println!("{problem}"),
            }
            return;
        }
        ["camera", _, ..] => Camera::open(chosen, wish, on_picture, on_end).map(|camera| {
            let (width, height) = (camera.width(), camera.height());
            println!("{width}x{height}, {} a second", camera.frame_rate());
            Box::new(camera) as _
        }),
        ["microphone", _, ..] => {
            let count = count.clone();
            let mut loudest = 0f32;
            let on_sound = move |sound: Sound| {
                let mut count = count.lock().unwrap();
                *count += 1;
                loudest = sound
                    .data
                    .iter()
                    .fold(loudest, |most, value| most.max(value.abs()));
                if *count % 50 == 0 {
                    println!("{:?}: up to {loudest:.4}", sound.time);
                    loudest = 0.0;
                }
            };
            Microphone::open(chosen, Effects::default(), on_sound, on_end).map(|microphone| {
                println!("{} channels", microphone.channels());
                Box::new(microphone) as _
            })
        }
        ["screen", id, ..] => {
            Screen::open(id, wish, true, on_picture, on_end).map(|screen| Box::new(screen) as _)
        }
        _ => return println!("see the start of examples/probe.rs"),
    };
    match result {
        Ok(running) => {
            std::thread::sleep(Duration::from_secs_f64(seconds));
            let stopping = Instant::now();
            drop(running);
            println!(
                "{} came. Stopped in {:?}",
                count.lock().unwrap(),
                stopping.elapsed()
            );
        }
        Err(problem) => println!("{problem}"),
    }
    if let (Some(file), Some(picture)) = (words.get(3), &*last.lock().unwrap()) {
        std::fs::write(file, ppm(picture)).unwrap();
    }
}

/// In gray unless it is a picture of a screen.
fn ppm(picture: &Picture) -> Vec<u8> {
    let (width, height) = (picture.width, picture.height);
    let mut file = format!("P6 {width} {height} 255\n").into_bytes();
    if picture.layout == Layout::Bgra {
        file.extend(
            picture
                .data
                .chunks_exact(4)
                .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]]),
        );
    } else {
        let bright = &picture.data[..(width * height) as usize];
        file.extend(bright.iter().flat_map(|value| [*value; 3]));
    }
    file
}
