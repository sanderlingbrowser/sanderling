//! Made up devices for tests and for computers without any. They are there if
//! `SANDERLING_PRETEND_DEVICES` is `1`, and then no others are.
//!
//! Every picture carries a number that [`counter`] reads again, also after a video codec.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::mode::{Mode, nearest};
use crate::repeat::Repeat;
use crate::sound::{BLOCK, Blocks, RATE};
use crate::{
    Device, Effects, Kind, Layout, OnEnd, OnPicture, Picture, Problem, Running, Source, SourceKind,
    Wish, now,
};

pub const CAMERA: &str = "pretend-camera";
pub const MICROPHONE: &str = "pretend-microphone";
pub const SPEAKER: &str = "pretend-speaker";
pub const SCREEN: &str = "pretend-screen";
pub const WINDOW: &str = "pretend-window";

/// What the microphone hears.
pub const PITCH: f64 = 440.0;

pub fn is_on() -> bool {
    static IS_ON: LazyLock<bool> = LazyLock::new(|| {
        std::env::var_os("SANDERLING_PRETEND_DEVICES").is_some_and(|on| on == "1")
    });
    *IS_ON
}

pub fn devices() -> Vec<Device> {
    // A test can have it be a real one of a sound server.
    let speaker = std::env::var("SANDERLING_PRETEND_SPEAKER").unwrap_or(SPEAKER.into());
    [
        (CAMERA, Kind::Camera, "Pretend camera"),
        (MICROPHONE, Kind::Microphone, "Pretend microphone"),
        (&speaker, Kind::Speaker, "Pretend speaker"),
    ]
    .map(|(id, kind, label): (&str, _, _)| Device {
        id: id.into(),
        kind,
        label: label.into(),
        group: "pretend".into(),
        is_default: true,
    })
    .into()
}

pub(crate) fn open_camera(
    id: Option<&str>,
    wish: Wish,
    mut on_picture: OnPicture,
) -> Result<(Mode, Running), Problem> {
    if id.is_some_and(|id| id != CAMERA) {
        return Err(Problem::NotFound);
    }
    let sizes = [(320, 240), (640, 480), (1280, 720), (1920, 1080)];
    let modes = sizes.map(|(width, height)| Mode {
        width,
        height,
        frame_rate: 30.0,
        is_packed: false,
    });
    let mode = modes[nearest(&modes, wish).ok_or(Problem::NotFound)?];
    let running = Repeat::new("Pretend device", mode.frame_rate, move |turn| {
        on_picture(paint(mode.width, mode.height, Layout::Nv12, turn as u16));
        true
    })?;
    Ok((mode, Box::new(running)))
}

pub(crate) fn open_microphone(
    id: Option<&str>,
    effects: Effects,
    start: impl FnOnce(u16, Effects) -> Blocks,
) -> Result<Running, Problem> {
    if id.is_some_and(|id| id != MICROPHONE) {
        return Err(Problem::NotFound);
    }
    // Suppressing noise would take the tone away, and the gain would change it.
    let left = Effects {
        echo_cancellation: effects.echo_cancellation,
        ..Effects::NONE
    };
    let mut blocks = start(1, left);
    let mut next = 0;
    let running = Repeat::new("Pretend device", 100.0, move |turn| {
        // A turn that was left out is made up for.
        while next <= turn {
            let tone: Vec<f32> = (0..BLOCK as u64)
                .map(|at| {
                    let time = (next * BLOCK as u64 + at) as f64 / f64::from(RATE);
                    (0.25 * (time * PITCH * std::f64::consts::TAU).sin()) as f32
                })
                .collect();
            blocks.push(&tone);
            next += 1;
        }
        true
    })?;
    Ok(Box::new(running))
}

const SCREEN_SIZE: (u32, u32) = (1280, 720);
const WINDOW_SIZE: (u32, u32) = (640, 480);
static IS_CLOSED: AtomicBool = AtomicBool::new(false);

/// Closes the window, or opens it again, to see what becomes of those who capture it.
pub fn close_window(is_closed: bool) {
    IS_CLOSED.store(is_closed, Ordering::SeqCst);
}

pub(crate) fn sources() -> Vec<Source> {
    let mut sources = vec![
        (SCREEN, SourceKind::Screen, "Pretend screen", SCREEN_SIZE),
        (WINDOW, SourceKind::Window, "Pretend window", WINDOW_SIZE),
    ];
    if IS_CLOSED.load(Ordering::SeqCst) {
        sources.pop();
    }
    let small = Wish {
        width: 320,
        height: 320,
        frame_rate: 1.0,
    };
    sources
        .into_iter()
        .map(|(id, kind, title, (width, height))| {
            let (width, height) = small.fit(width, height);
            Source {
                id: id.into(),
                kind,
                title: title.into(),
                preview: Some(paint(width, height, Layout::Bgra, 0)),
                system_asks: false,
            }
        })
        .collect()
}

pub(crate) fn open_screen(
    id: &str,
    wish: Wish,
    mut on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Option<SourceKind>, Running), Problem> {
    let (kind, size) = match id {
        SCREEN => (SourceKind::Screen, SCREEN_SIZE),
        WINDOW if !IS_CLOSED.load(Ordering::SeqCst) => (SourceKind::Window, WINDOW_SIZE),
        _ => return Err(Problem::NotFound),
    };
    let (width, height) = wish.fit(size.0, size.1);
    let on_end = Mutex::new(Some(on_end));
    let running = Repeat::new("Pretend device", wish.frame_rate.min(60.0), move |turn| {
        if kind == SourceKind::Window && IS_CLOSED.load(Ordering::SeqCst) {
            let on_end = on_end.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(on_end) = on_end {
                on_end(Problem::NotFound);
            }
            return false;
        }
        on_picture(paint(width, height, Layout::Bgra, turn as u16));
        true
    })?;
    Ok((Some(kind), Box::new(running)))
}

/// White, yellow, cyan, green, magenta, red, blue and black: brightness, blue and red, as BT.601
/// has them, and the same as blue, green and red.
const COLORS: [([u8; 3], [u8; 3]); 8] = [
    ([235, 128, 128], [255, 255, 255]),
    ([210, 16, 146], [0, 255, 255]),
    ([170, 166, 16], [255, 255, 0]),
    ([145, 54, 34], [0, 255, 0]),
    ([106, 202, 222], [255, 0, 255]),
    ([81, 90, 240], [0, 0, 255]),
    ([41, 240, 110], [255, 0, 0]),
    ([16, 128, 128], [0, 0, 0]),
];
const WHITE: usize = 0;
const BLACK: usize = 7;

/// How many bits of the number are in a picture.
const BITS: u32 = 16;

/// Colored stripes that move to the left, under a row of black and white fields for the bits of
/// the number, the highest first. That row is an eighth of the height.
fn paint(width: u32, height: u32, layout: Layout, number: u16) -> Picture {
    let color = |x: u32, is_top: bool| {
        let at = if is_top {
            let bit = BITS - 1 - x * BITS / width;
            if number >> bit & 1 == 1 { WHITE } else { BLACK }
        } else {
            let shift = u32::from(number) * 4 % width;
            ((x + shift) % width * 8 / width) as usize
        };
        COLORS[at]
    };
    let top = height / 8;
    let mut data = Vec::with_capacity(layout.size(width, height));
    let mut plane = |rows: u32, top: u32, make: &dyn Fn(bool) -> Vec<u8>| {
        let (first, other) = (make(true), make(false));
        (0..rows).for_each(|y| data.extend(if y < top { &first } else { &other }));
    };
    match layout {
        Layout::Bgra => plane(height, top, &|is_top| {
            let pixel = |x| {
                let [blue, green, red] = color(x, is_top).1;
                [blue, green, red, 255]
            };
            (0..width).flat_map(pixel).collect()
        }),
        Layout::Nv12 | Layout::I420 => {
            plane(height, top, &|is_top| {
                (0..width).map(|x| color(x, is_top).0[0]).collect()
            });
            let colors = |parts: &'static [usize]| {
                move |is_top| {
                    (0..width.div_ceil(2))
                        .flat_map(|x| parts.iter().map(move |part| (x, *part)))
                        .map(|(x, part)| color(x * 2, is_top).0[part])
                        .collect()
                }
            };
            let (rows, top) = (height.div_ceil(2), top / 2);
            if layout == Layout::Nv12 {
                plane(rows, top, &colors(&[1, 2]));
            } else {
                plane(rows, top, &colors(&[1]));
                plane(rows, top, &colors(&[2]));
            }
        }
    }
    Picture {
        width,
        height,
        layout,
        data,
        time: now(),
    }
}

/// The number in a picture of the pretend camera, screen or window, whatever its layout and size
/// have become. It goes up by one for each picture and starts again after 65535. None if this
/// is no such picture.
pub fn counter(picture: &Picture) -> Option<u16> {
    let (width, height) = (picture.width, picture.height);
    if width < BITS || height < 16 || picture.data.len() < picture.layout.size(width, height) {
        return None;
    }
    let y = (height / 16) as usize;
    (0..BITS).try_fold(0, |number, bit| {
        let x = ((bit * 2 + 1) * width / (BITS * 2)) as usize;
        let at = y * width as usize + x;
        let bright = match picture.layout {
            // Green is most of it.
            Layout::Bgra => picture.data[at * 4 + 1],
            _ => picture.data[at],
        };
        match bright {
            0..80 => Some(number << 1),
            176.. => Some(number << 1 | 1),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use super::*;
    #[cfg(not(target_os = "macos"))]
    use crate::unpack::shrink;

    #[test]
    fn numbers() {
        for layout in [Layout::Nv12, Layout::I420, Layout::Bgra] {
            for (width, height) in [(640, 480), (321, 241), (16, 16)] {
                for number in [0, 1, 0x8001, 12345, 65535] {
                    let picture = paint(width, height, layout, number);
                    assert_eq!(picture.data.len(), layout.size(width, height));
                    assert_eq!(counter(&picture), Some(number));
                }
            }
        }
        let mut picture = paint(1280, 720, Layout::Bgra, 777);
        #[cfg(not(target_os = "macos"))]
        {
            picture.data = shrink(picture.data, (1280, 720), (320, 180));
            (picture.width, picture.height) = (320, 180);
        }
        assert_eq!(counter(&picture), Some(777));
        picture.data.fill(128);
        assert_eq!(counter(&picture), None);
        picture.data.clear();
        assert_eq!(counter(&picture), None);
    }

    #[test]
    fn camera() {
        let (sender, pictures) = channel();
        let wish = Wish {
            width: 1200,
            height: 700,
            frame_rate: 30.0,
        };
        let send = Box::new(move |picture| sender.send(picture).unwrap());
        let (mode, running) = open_camera(Some(CAMERA), wish, send).unwrap();
        assert_eq!((mode.width, mode.height), (1280, 720));
        let start = Instant::now();
        let first: Vec<Picture> = pictures.iter().take(10).collect();
        assert!(start.elapsed() > Duration::from_millis(200));
        for pair in first.windows(2) {
            assert!(counter(&pair[0]) < counter(&pair[1]));
            assert!(pair[0].time < pair[1].time);
            assert_ne!(pair[0].data, pair[1].data);
        }
        drop(running);
        // Nothing comes after it is dropped: the sender is gone too.
        assert!(pictures.iter().count() < 5);
        assert!(open_camera(Some("other"), wish, Box::new(|_| {})).is_err());
    }

    #[test]
    fn microphone() {
        let (sender, sounds) = channel();
        let start = |channels, _| {
            Blocks::new(
                channels,
                Effects::NONE,
                Box::new(move |sound| sender.send(sound).unwrap()),
            )
        };
        let running = open_microphone(None, Effects::default(), start).unwrap();
        let data: Vec<f32> = sounds
            .iter()
            .take(50)
            .flat_map(|sound| sound.data)
            .collect();
        drop(running);
        let ups = data
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        // Half a second.
        assert!((219..=221).contains(&ups), "{ups}");
    }

    #[test]
    fn window_that_closes() {
        let (sender, pictures) = channel();
        let ended = Arc::new(Mutex::new(None));
        let other = ended.clone();
        let (kind, _running) = open_screen(
            WINDOW,
            Wish::default(),
            Box::new(move |picture| drop(sender.send(picture))),
            Box::new(move |problem| *other.lock().unwrap() = Some(problem)),
        )
        .unwrap();
        assert_eq!(kind, Some(SourceKind::Window));
        assert!(counter(&pictures.recv().unwrap()).is_some());
        assert_eq!(sources().len(), 2);
        close_window(true);
        // Ends as the thread does.
        pictures.iter().for_each(drop);
        assert_eq!(*ended.lock().unwrap(), Some(Problem::NotFound));
        assert_eq!(sources().len(), 1);
        close_window(false);
    }
}
