//! Makes a moving 3D figure from any words, on the computer itself. Nothing is sent anywhere.
//!
//! One model draws a picture of the wish, a second one makes a solid figure of the picture, and
//! the `sculpt` crate draws and moves it. [`Studio`] is for the browser: it fetches the files, asks
//! the `policy` crate about every wish and makes one figure at a time.
//! Both models are plain sums over numbers from files.

mod cut;
mod eye;
mod figure;
mod files;
mod numbers;
mod picture;
mod solid;
mod studio;
pub mod weights;
mod words;

use std::path::Path;
use std::sync::atomic::AtomicBool;

pub use figure::Figure;
pub use files::{Fetch, size};
use numbers::{Model, Stopped};
pub use studio::{Made, Order, Say, State, Studio};
use weights::Weights;

/// The files of a folder that [`Imagination::open`] needs.
pub const FILES: [&str; 5] =
    ["words.txt", "words.sand", "picture.sand", "solid.sand", "eye.sand"];

/// From here on a picture is refused.
const MOST_ADULT: f32 = 0.35;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// A file is missing or broken.
    Files,
    /// The picture had nothing that could be taken out. Another seed may help.
    Nothing,
    /// It does not belong here. See the `policy` crate for what.
    NotThis,
    /// It looks like a human, and avatars show none.
    Human,
    Stopped,
}

impl From<Stopped> for Trouble {
    fn from(_: Stopped) -> Trouble {
        Trouble::Stopped
    }
}

/// Both models, ready. Let it go when it isn't needed: it keeps their files in memory.
pub struct Imagination {
    pieces: words::Pieces,
    words: Weights,
    picture: Weights,
    solid: Weights,
    eye: Weights,
}

impl Imagination {
    pub fn open(folder: &Path) -> Result<Imagination, Trouble> {
        let read = |name: &str| std::fs::read(folder.join(name)).map_err(|_| Trouble::Files);
        let weights = |name: &str| Weights::read(read(name)?).ok_or(Trouble::Files);
        let pieces = String::from_utf8(read(FILES[0])?).map_err(|_| Trouble::Files)?;
        Ok(Imagination {
            pieces: words::Pieces::read(&pieces).ok_or(Trouble::Files)?,
            words: weights(FILES[1])?,
            picture: weights(FILES[2])?,
            solid: weights(FILES[3])?,
            eye: weights(FILES[4])?,
        })
    }

    /// Takes some seconds on four processors. Ask the `policy` crate about the wish before.
    /// Another `seed` gives another figure. `done` hears how far it is, from 0 to 1.
    pub fn figure(
        &self,
        wish: &str,
        seed: u64,
        stop: &AtomicBool,
        mut done: impl FnMut(f32),
    ) -> Result<Figure, Trouble> {
        let wish: String = wish.split_whitespace().collect::<Vec<_>>().join(" ");
        let wish: String = wish.chars().take(200).collect();
        let first = cut::Ground::of(&wish);
        let other = match first {
            cut::Ground::Green => cut::Ground::Blue,
            cut::Ground::Blue => cut::Ground::Green,
        };
        // If the thing has the color of its ground, the other ground is better.
        let cut = match self.picture(&wish, first, seed, stop, |v| done(v * 0.4))? {
            Some(cut) => cut,
            None => self
                .picture(&wish, other, seed, stop, |v| done(v * 0.4))?
                .ok_or(Trouble::Nothing)?,
        };
        let model = Model { weights: &self.solid, stop };
        let solid = solid::build(&model, &cut.picture, 128, |v| done(0.4 + v * 0.58))?;
        if solid.triangles.is_empty() {
            return Err(Trouble::Nothing);
        }
        let figure = Figure::of(solid, &cut);
        // What is harmless from the front may not be from the side.
        for picture in figure.sides().ok_or(Trouble::Nothing)? {
            self.look(&picture, stop)?;
        }
        done(1.0);
        Ok(figure)
    }

    /// How likely a picture is for adults only, from 0 to 1. A square of RGB rows, 0 to 1.
    pub fn adult(&self, picture: &[f32], stop: &AtomicBool) -> Result<f32, Trouble> {
        Ok(eye::look(&Model { weights: &self.eye, stop }, picture)?.adult)
    }

    fn look(&self, picture: &[f32], stop: &AtomicBool) -> Result<(), Trouble> {
        if self.adult(picture, stop)? > MOST_ADULT { Err(Trouble::NotThis) } else { Ok(()) }
    }

    fn picture(
        &self,
        wish: &str,
        ground: cut::Ground,
        seed: u64,
        stop: &AtomicBool,
        done: impl FnMut(f32),
    ) -> Result<Option<cut::Cut>, Trouble> {
        let text = format!(
            "a cute 3D render of {wish}, single object, full view, centered, soft even light, \
             isolated on a {}",
            ground.words()
        );
        let words =
            picture::read(&Model { weights: &self.words, stop }, &self.pieces.split(&text))?;
        let model = Model { weights: &self.picture, stop };
        let picture = picture::draw(&model, &words, seed, done)?;
        self.look(&picture, stop)?;
        Ok(cut::cut(&picture, ground))
    }
}
