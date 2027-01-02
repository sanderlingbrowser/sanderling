//! 3D avatars that people describe in words. This computer makes them, see the `imagine` crate,
//! and nothing about them is sent anywhere.
//!
//! The page with the settings shows them. It asks again and again while something is being made.

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use image::{ImageFormat, RgbaImage, imageops};
use sanderling_imagine::{Fetch, Figure, Order, Say, State, Studio};
use sanderling_policy::{Use, check};
use sanderling_sculpt::{Easel, Pose, Sculpture};
use serde_json::{Value, json};

use sanderling::memory;

const FOLDER: &str = "avatars";

/// So many come for one wish, one after the other.
const VARIATIONS: u32 = 3;
/// Older ones go. Each takes about a megabyte.
const MOST_KEPT: usize = 30;

/// A still picture, as large as a profile's own is, see `profiles`.
const STILL: usize = 256;
/// The moving one is a sheet of pictures: so many in a row, and so many rows.
const SHEET: usize = 8;
const MOVING: usize = 128;

/// One that is finished.
struct Avatar {
    id: u64,
    figure: Arc<Figure>,
    /// PNG.
    still: Vec<u8>,
    sheet: Vec<u8>,
}

#[derive(Default)]
struct Board {
    wish: String,
    /// The newest come first.
    all: Vec<Arc<Avatar>>,
    /// The number of the order that somebody waits for, and how far it is.
    order: Option<(u64, f32)>,
    /// How many of it are still to come.
    left: u32,
    trouble: Option<Say>,
}

/// All windows share these.
pub struct Avatars {
    pub studio: Arc<Studio>,
    board: Arc<Mutex<Board>>,
    numbers: Arc<AtomicU64>,
}

fn lock(board: &Mutex<Board>) -> MutexGuard<'_, Board> {
    board.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Avatars {
    /// `shared` is the folder that all profiles have together.
    pub fn new(shared: &Path, fetch: Fetch) -> Self {
        let studio = Studio::new(shared.join(FOLDER), fetch, memory::available, Box::new(|| ()));
        Self {
            studio: Arc::new(studio),
            board: Arc::default(),
            // Another start gives other variations of the same words.
            numbers: Arc::new(AtomicU64::new(
                std::time::UNIX_EPOCH.elapsed().map_or(1, |time| time.as_millis() as u64),
            )),
        }
    }

    /// Starts to make some, in place of those that are still being made. Finished ones stay.
    /// Without the models it only says whether the words are fine, before anybody is asked to
    /// fetch half a gigabyte for them.
    pub fn describe(&self, wish: &str) -> Result<(), Say> {
        let wish: String = wish.split_whitespace().collect::<Vec<_>>().join(" ");
        let wish: String = wish.chars().take(200).collect();
        if self.studio.state() != State::Ready {
            return check(&wish, Use::Avatar).map_err(Say::from);
        }
        let first = self.numbers.fetch_add(1000, Ordering::Relaxed);
        // The one before ends by itself when its number is not there any more.
        let order = self.studio.order(&wish, Use::Avatar, first, VARIATIONS)?;
        {
            let mut board = lock(&self.board);
            board.wish = wish;
            board.order = Some((first, 0.0));
            board.left = VARIATIONS;
            board.trouble = None;
        }
        let board = self.board.clone();
        let started =
            thread::Builder::new().name("Avatars".into()).spawn(move || watch(&board, &order, first));
        started.map(drop).map_err(|error| {
            lock(&self.board).order = None;
            Say::from(format!("It could not start: {error}").as_str())
        })
    }

    pub fn stop(&self) {
        lock(&self.board).order = None;
    }

    /// For the page. Only `id`s, as the pictures are large, see `picture`.
    pub fn state(&self) -> Value {
        let (state, done, total, trouble) = match self.studio.state() {
            State::Missing { bytes, trouble } => ("missing", 0, bytes, trouble),
            State::Downloading { done, total } => ("downloading", done, total, None),
            State::Ready => ("ready", 0, 0, None),
        };
        let board = lock(&self.board);
        json!({
            "state": state,
            "done": done,
            "total": total,
            "trouble": trouble.or_else(|| board.trouble.as_ref().map(|say| say.text.clone())),
            "idea": board.trouble.as_ref().and_then(|say| say.idea.clone()),
            "wish": board.wish,
            "left": board.order.map_or(0, |_| board.left),
            "progress": board.order.map_or(0.0, |(_, progress)| progress),
            "all": board.all.iter().map(|avatar| avatar.id.to_string()).collect::<Vec<_>>(),
        })
    }

    fn find(&self, id: &str) -> Option<Arc<Avatar>> {
        lock(&self.board).all.iter().find(|avatar| avatar.id.to_string() == id).cloned()
    }

    /// For the page: one that stands still and one that moves, both PNG in base64.
    pub fn picture(&self, id: &str) -> Value {
        match self.find(id) {
            Some(avatar) => json!({
                "still": BASE64_STANDARD.encode(&avatar.still),
                "sheet": BASE64_STANDARD.encode(&avatar.sheet),
                "columns": SHEET,
            }),
            None => json!({ "error": "This one is gone." }),
        }
    }

    /// The figure itself, for the folder of a profile.
    pub fn file(&self, id: &str) -> Option<Vec<u8>> {
        self.find(id).map(|avatar| avatar.figure.bytes())
    }
}

/// Takes each figure as soon as it is done. Dropping the order at the end stops what is left.
fn watch(board: &Mutex<Board>, order: &Order, number: u64) {
    let mut taken = 0;
    loop {
        let made = order.made();
        for figure in &made.figures[taken..] {
            let avatar = finish(figure.clone(), number + taken as u64);
            taken += 1;
            let mut board = lock(board);
            if board.order.is_none_or(|(other, _)| other != number) {
                return;
            }
            board.left = VARIATIONS.saturating_sub(taken as u32);
            if let Some(avatar) = avatar {
                board.all.insert(0, Arc::new(avatar));
                board.all.truncate(MOST_KEPT);
            }
        }
        {
            let mut board = lock(board);
            if board.order.is_none_or(|(other, _)| other != number) {
                return;
            }
            board.order = (!made.is_over).then_some((number, made.progress));
            if made.is_over {
                board.trouble = made.trouble;
                return;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn finish(figure: Arc<Figure>, id: u64) -> Option<Avatar> {
    let sculpture = figure.sculpture()?;
    let mut easel = Easel::default();
    let still = draw(&sculpture, &mut easel, STILL * 2, 0.0)?;
    let still =
        imageops::resize(&still, STILL as u32, STILL as u32, imageops::FilterType::Triangle);
    let side = (SHEET * MOVING) as u32;
    let mut sheet = RgbaImage::new(side, side);
    for i in 0..SHEET * SHEET {
        let one = draw(&sculpture, &mut easel, MOVING, i as f32 / (SHEET * SHEET) as f32)?;
        let (x, y) = (i % SHEET * MOVING, i / SHEET * MOVING);
        imageops::replace(&mut sheet, &one, x as i64, y as i64);
    }
    Some(Avatar { id, still: png(&still)?, sheet: png(&sheet)?, figure })
}

/// One moment of a movement that ends as it began: it looks to one side, to the other, and nods.
/// From 0 to 1.
pub fn pose(moment: f32) -> Pose {
    let turn = moment * std::f32::consts::TAU;
    Pose {
        energy: 0.0,
        look: (turn.sin() * 0.9, (turn * 2.0).cos() * 0.25 - 0.25),
        heading: turn.sin() * 16.0,
        ..Pose::default()
    }
}

fn draw(sculpture: &Sculpture, easel: &mut Easel, side: usize, moment: f32) -> Option<RgbaImage> {
    let mut pixels = vec![0; side * side * 4];
    sculpture.draw(easel, &mut pixels, side, side, &pose(moment));
    // The page wants colors that are not multiplied by how much one sees through them.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = pixel[3] as u32;
        if alpha > 0 {
            for color in &mut pixel[..3] {
                *color = (*color as u32 * 255 / alpha).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(side as u32, side as u32, pixels)
}

fn png(image: &RgbaImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_missing() {
        let avatars = Avatars::new(Path::new("/no/such/folder"), Box::new(|_, _, _| None));
        let state = avatars.state();
        assert_eq!(state["state"], "missing");
        assert!(state["total"].as_u64().unwrap() > 400_000_000);
        assert!(avatars.describe("a naked lady").unwrap_err().text.starts_with("I can't draw"));
        let offer = avatars.describe("a woman with red curls").unwrap_err();
        assert!(offer.idea.unwrap().ends_with("with red curls"));
        assert!(avatars.describe("a fox").is_ok() && avatars.state()["left"] == 0);
        assert!(avatars.picture("1")["error"].is_string() && avatars.file("1").is_none());
    }
}
