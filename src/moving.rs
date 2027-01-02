//! A profile's 3D avatar that moves while the mouse is on it in the menu, see `avatars`.
//!
//! A thread draws all pictures of one round ahead, in the size they show in, so that the window
//! only has to copy them. They go with the menu.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_sculpt::Easel;
use vello_cpu::Pixmap;
use vello_cpu::peniko::color::PremulRgba8;

use crate::{avatars, profiles};

/// Pictures in one round, which ends as it began, and how long each of them shows.
const ROUND: usize = 150;
const EACH: Duration = Duration::from_millis(33);

type Pictures = Mutex<Vec<Arc<Pixmap>>>;

pub struct Moving {
    /// Of the profile.
    id: String,
    /// None until the mouse was on it once.
    pictures: Option<Arc<Pictures>>,
    /// Since when it moves, and the number of the picture that shows. None while it stands still.
    now: Option<(Instant, usize)>,
}

impl Moving {
    pub fn new(id: String) -> Self {
        Self { id, pictures: None, now: None }
    }

    /// Starts to move, or goes on. `size` is in pixels of the screen. Returns whether another
    /// picture shows now.
    pub fn go(&mut self, size: u32) -> bool {
        let pictures = self.pictures.get_or_insert_with(|| {
            let pictures = Arc::<Pictures>::default();
            let (into, id) = (Arc::downgrade(&pictures), self.id.clone());
            let work = move || draw_all(&id, size as usize, &into);
            // Without the thread it just stands still.
            let _ = thread::Builder::new().name("Moving avatar".into()).spawn(work);
            pictures
        });
        let ready = pictures.lock().unwrap_or_else(PoisonError::into_inner).len();
        if ready == 0 {
            return false;
        }
        let (since, shown) = *self.now.get_or_insert((Instant::now(), usize::MAX));
        let wanted = (since.elapsed().as_millis() / EACH.as_millis()) as usize;
        // It waits for the thread if that is slow.
        let next = if ready == ROUND { wanted % ROUND } else { wanted.min(ready - 1) };
        self.now = Some((since, next));
        next != shown
    }

    /// Shows the still picture again. Returns whether it moved.
    pub fn rest(&mut self) -> bool {
        self.now.take().is_some()
    }

    /// When to call `go` again.
    pub fn next(&self) -> Instant {
        Instant::now() + EACH
    }

    /// None while it stands still.
    pub fn picture(&self) -> Option<Arc<Pixmap>> {
        let (_, index) = self.now?;
        let pictures = self.pictures.as_ref()?.lock().unwrap_or_else(PoisonError::into_inner);
        pictures.get(index).cloned()
    }
}

/// Stops when the menu has gone.
fn draw_all(id: &str, size: usize, into: &Weak<Pictures>) {
    let Some(sculpture) = profiles::figure(id).and_then(|figure| figure.sculpture()) else {
        return;
    };
    let mut easel = Easel::default();
    // Twice as large, for smooth edges.
    let side = size * 2;
    let mut pixels = vec![0; side * side * 4];
    for index in 0..ROUND {
        let pose = avatars::pose(index as f32 / ROUND as f32);
        sculpture.draw(&mut easel, &mut pixels, side, side, &pose);
        let picture = Arc::new(halved(&pixels, size));
        let Some(into) = into.upgrade() else {
            return;
        };
        into.lock().unwrap_or_else(PoisonError::into_inner).push(picture);
    }
}

/// The mean of each four pixels. Their colors are multiplied by their alpha already.
fn halved(pixels: &[u8], size: usize) -> Pixmap {
    let pixel = |index: usize| {
        let (x, y) = (index % size * 2, index / size * 2);
        let [r, g, b, a] = std::array::from_fn(|part| {
            let at = |x: usize, y: usize| u32::from(pixels[(y * size * 2 + x) * 4 + part]);
            ((at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1) + 2) / 4) as u8
        });
        PremulRgba8 { r, g, b, a }
    };
    Pixmap::from_parts((0..size * size).map(pixel).collect(), size as u16, size as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        let small = halved(&[[40, 0, 0, 40], [0; 4], [0; 4], [0, 0, 80, 80]].concat(), 1);
        assert_eq!(small.data()[0], PremulRgba8 { r: 10, g: 0, b: 20, a: 30 });
    }

    #[test]
    fn stands_still_without_a_figure() {
        let mut moving = Moving::new("no-such".into());
        assert!(!moving.go(20) && moving.picture().is_none() && !moving.rest());
    }
}
