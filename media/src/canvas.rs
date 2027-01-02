//! The track of a canvas. The page's own thread only gives what was drawn. Making it a picture as
//! in a video takes a while and happens here, on a thread of its own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use servo_base::generic_channel::GenericSharedMemoryPool;
use servo_media::player::video::{VideoColor, VideoMatrix};
use servo_media::streams::MediaStreamType;

use crate::decode::{Picture, picture_size};
use crate::format::Micros;
use crate::track::{Feed, Frame, StreamTrack};

/// What was drawn. See-through parts are black, as in a recording.
pub struct Drawing {
    pub width: u32,
    pub height: u32,
    /// Four bytes for each pixel.
    pub pixels: Bytes,
    /// Whether red comes first, and not blue.
    pub red_first: bool,
    /// Whether the colours are still to be multiplied by how opaque they are.
    pub see_through: bool,
}

#[derive(Default)]
struct Work {
    /// Only the newest one: a slow computer leaves out some.
    drawing: Option<(Drawing, Micros)>,
    remind: Option<Instant>,
    closed: bool,
}

type Shared = Arc<(Mutex<Work>, Condvar)>;

/// Where a canvas puts what was drawn. The track ends when this is dropped.
pub struct CanvasFeed {
    shared: Shared,
    feed: Arc<Feed>,
    unused: Arc<AtomicBool>,
    began: Instant,
}

fn lock(work: &Mutex<Work>) -> MutexGuard<'_, Work> {
    work.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CanvasFeed {
    /// `wanted` is called on another thread when somebody begins to look, when a reminder is due,
    /// and when it [is over](Self::is_over).
    pub fn new(wanted: impl Fn() + Send + Sync + 'static) -> Option<(StreamTrack, Self)> {
        let unused = Arc::new(AtomicBool::new(false));
        let is_unused = unused.clone();
        let wanted = Arc::new(wanted);
        let over = wanted.clone();
        let (track, feed) = StreamTrack::new(MediaStreamType::Video, move || {
            is_unused.store(true, Ordering::Relaxed);
            over();
        });
        let looks = wanted.clone();
        feed.on_heard(move || looks());
        let feed = Arc::new(feed);
        let shared = Shared::default();
        let (theirs, given) = (shared.clone(), Arc::downgrade(&feed));
        let run = move || {
            let mut pool = GenericSharedMemoryPool::default();
            let mut work = lock(&theirs.0);
            while !work.closed {
                if let Some((drawing, time)) = work.drawing.take() {
                    drop(work);
                    if let Some(picture) = picture(&drawing, time, &mut pool)
                        && let Some(feed) = given.upgrade()
                    {
                        feed.picture(Frame { picture, rotation: 0 });
                    }
                    work = lock(&theirs.0);
                    continue;
                }
                let left = work.remind.map(|due| due.saturating_duration_since(Instant::now()));
                if left == Some(Duration::ZERO) {
                    work.remind = None;
                    drop(work);
                    wanted();
                    work = lock(&theirs.0);
                    continue;
                }
                let wait = left.unwrap_or(Duration::from_secs(60));
                let waited = theirs.1.wait_timeout(work, wait);
                work = waited.unwrap_or_else(PoisonError::into_inner).0;
            }
        };
        thread::Builder::new().name("Canvas track".into()).spawn(run).ok()?;
        Some((track, Self { shared, feed, unused, began: Instant::now() }))
    }

    /// Whether anybody looks. If not, nothing has to be read back.
    pub fn is_wanted(&self) -> bool {
        self.feed.is_heard()
    }

    /// Whether all its tracks were stopped.
    pub fn is_over(&self) -> bool {
        self.unused.load(Ordering::Relaxed)
    }

    pub fn draw(&self, drawing: Drawing) {
        let time = self.began.elapsed().as_micros() as Micros;
        lock(&self.shared.0).drawing = Some((drawing, time));
        self.shared.1.notify_all();
    }

    /// Asks again after this time, instead of any time before.
    pub fn remind(&self, after: Duration) {
        lock(&self.shared.0).remind = Some(Instant::now() + after);
        self.shared.1.notify_all();
    }
}

impl Drop for CanvasFeed {
    fn drop(&mut self) {
        lock(&self.shared.0).closed = true;
        self.shared.1.notify_all();
    }
}

pub(crate) fn picture(drawing: &Drawing, pts: Micros, pool: &mut GenericSharedMemoryPool) -> Option<Picture> {
    let (width, height) = (drawing.width as usize, drawing.height as usize);
    let length = width.checked_mul(height)?.checked_mul(4)?;
    if length == 0 || drawing.pixels.len() != length {
        return None;
    }
    let color = VideoColor { matrix: VideoMatrix::Rec601, full_range: false };
    let fill = |out: &mut [u8]| {
        to_planes(drawing, width, height, out);
        Ok::<_, ()>(())
    };
    let pixels = pool.filled(picture_size(drawing.width, drawing.height), fill).ok()?;
    Picture::new(pts, drawing.width, drawing.height, pixels, color)
}

/// In the way of Rec. 601, as encoders for calls and recordings take it.
fn to_planes(drawing: &Drawing, width: usize, height: usize, out: &mut [u8]) {
    let (luma, colors) = out.split_at_mut(width * height);
    let read = |pixel: &[u8; 4]| {
        let mut color = [0, 1, 2].map(|at| u32::from(pixel[at]));
        if drawing.see_through && pixel[3] != 255 {
            color = color.map(|value| (value * u32::from(pixel[3]) + 127) / 255);
        }
        if drawing.red_first {
            color.reverse();
        }
        color.map(|value| value as i32)
    };
    let lines = drawing.pixels.chunks_exact(width * 4);
    for (from, to) in lines.zip(luma.chunks_exact_mut(width)) {
        for (pixel, value) in from.as_chunks::<4>().0.iter().zip(to) {
            let [blue, green, red] = read(pixel);
            *value = (((66 * red + 129 * green + 25 * blue + 128) >> 8) + 16) as u8;
        }
    }
    let rows = colors.chunks_exact_mut(width.div_ceil(2) * 2);
    for (two, row) in drawing.pixels.chunks(width * 8).zip(rows) {
        // The last line and column count twice if there is no other.
        let (first, second) = two.split_at(width * 4);
        let second = if second.is_empty() { first } else { second };
        let columns = first.chunks(8).zip(second.chunks(8));
        for ((above, below), pair) in columns.zip(row.as_chunks_mut::<2>().0) {
            let mut sum = [0; 3];
            for pixels in [above, below] {
                let pixels = pixels.as_chunks::<4>().0;
                for pixel in [&pixels[0], &pixels[pixels.len() - 1]] {
                    let color = read(pixel);
                    sum = [0, 1, 2].map(|at| sum[at] + color[at]);
                }
            }
            let [blue, green, red] = sum;
            let value = |sum: i32| (((sum + 512) >> 10) + 128) as u8;
            *pair = [
                value(112 * blue - 74 * green - 38 * red),
                value(112 * red - 94 * green - 18 * blue),
            ];
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::track::Live;

    #[test]
    fn gives_what_was_drawn() {
        let (ask, asked) = channel();
        let ask = Mutex::new(ask);
        let (track, canvas) = CanvasFeed::new(move || {
            let _ = ask.lock().unwrap().send(());
        })
        .unwrap();
        assert!(!canvas.is_wanted());
        assert!(asked.try_recv().is_err());
        let (sender, heard) = channel();
        let listener = track.listen(move |live| {
            if let Live::Picture(frame) = live {
                let _ = sender.send(frame);
            }
        });
        asked.try_recv().expect("somebody looks now");
        assert!(canvas.is_wanted());

        // Red, half red on nothing, and blue at an odd size.
        let row = [[255, 0, 0, 255], [255, 0, 0, 128], [0, 0, 255, 255]].concat();
        let pixels = row.repeat(3).into();
        canvas.draw(Drawing { width: 3, height: 3, pixels, red_first: true, see_through: true });
        let frame = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(track.size(), Some((3, 3)));
        let pixels = frame.to_bgra();
        let near = |at: usize, wanted: [u8; 3], most: u8| {
            let pixel = &pixels[at * 4..][..3];
            let off = pixel.iter().zip(wanted).map(|(is, wanted)| is.abs_diff(wanted)).max();
            assert!(off <= Some(most), "{pixel:?} instead of {wanted:?}");
        };
        // The first two share their colour, but not their brightness.
        near(8, [255, 0, 0], 3);
        assert!(pixels[2] > 190 && pixels[0] < 30, "{:?}", &pixels[..4]);

        canvas.remind(Duration::from_millis(20));
        asked.recv_timeout(Duration::from_secs(5)).expect("a reminder");
        // Damaged ones do nothing.
        canvas.draw(Drawing {
            width: 9,
            height: 9,
            pixels: vec![0; 7].into(),
            red_first: false,
            see_through: false,
        });
        drop(listener);
        assert!(!canvas.is_wanted() && !canvas.is_over());
        track.stop();
        assert!(canvas.is_over());
    }
}
