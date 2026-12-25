use alloc::boxed::Box;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::fmt;
use core::ops::Deref;
use core::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use j8pages::Pages;

/// The text of a script. A long one is packed while nobody reads it for a while, and stays at its address through that:
/// what refers to parts of it needs to have it [read](Self::read) only while it looks at them.
#[derive(Clone)]
pub struct ScriptText(Arc<Inner>);

struct Inner {
    start: NonNull<u8>,
    len: usize,
    /// For a long one. A short one is in a box.
    own: Option<Own>,
}

struct Own {
    pages: Pages,
    state: Mutex<Paged>,
}

struct Paged {
    readers: usize,
    /// When the last one was done.
    read: Instant,
    /// How long nobody has to read it before it goes.
    patience: Duration,
    /// It is not at its address, only in `packed`.
    away: bool,
    packed: Packed,
}

#[derive(Default)]
enum Packed {
    #[default]
    NotYet,
    /// Stays when the text is back, for the next time. In pages of its own too: it lasts, and would keep others with what else the thread has used.
    As(Pages),
    /// It would hardly be smaller.
    Never,
}

// SAFETY: the text only changes under the lock, while nobody reads it.
unsafe impl Send for Inner {}
// SAFETY: as above.
unsafe impl Sync for Inner {}

impl Paged {
    /// What is left of the time to wait, if nobody reads it until then.
    fn left(&self) -> Duration {
        if self.readers > 0 { self.patience } else { self.patience.saturating_sub(self.read.elapsed()) }
    }
}

impl ScriptText {
    /// Shorter ones are not packed.
    const SHORTEST: usize = 16 << 10;
    /// How long to wait before a text is packed, at first and at most. Each time that it comes back doubles it.
    const PATIENCE: (Duration, Duration) = (Duration::from_secs(2), Duration::from_mins(1));

    /// `text` after so many empty lines.
    pub fn below(lines: usize, text: &str) -> Self {
        let len = lines + text.len();
        let own = (len >= Self::SHORTEST).then(|| Own {
            pages: Pages::new(len),
            state: Mutex::new(Paged { readers: 0, read: Instant::now(), patience: Self::PATIENCE.0, away: false, packed: Packed::NotYet }),
        });
        let start = own.as_ref().map_or_else(|| NonNull::from(Box::leak(alloc::vec![0u8; len].into_boxed_slice())).cast(), |o| o.pages.start());
        // SAFETY: there is room for `len` bytes, which nobody else knows of yet.
        unsafe {
            start.write_bytes(b'\n', lines);
            start.add(lines).copy_from_nonoverlapping(NonNull::from(text.as_bytes()).cast(), text.len());
        }
        let text = Self(Arc::new(Inner { start, len, own }));
        if text.0.own.is_some() {
            Packer::see_to(&text);
        }
        text
    }

    pub fn len(&self) -> usize {
        self.0.len
    }

    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    /// Whether `part` is at an address in the text.
    pub fn holds(&self, part: &str) -> bool {
        let start = self.0.start.as_ptr().addr();
        (start..start + self.0.len).contains(&part.as_ptr().addr())
    }

    /// The text, which stays where it is for as long as the reading.
    pub fn read(&self) -> Reading<'_> {
        if let Some(own) = &self.0.own {
            let mut paged = own.state();
            paged.readers += 1;
            if paged.away {
                own.unpack(&paged);
                paged.away = false;
                paged.patience = (paged.patience * 2).min(Self::PATIENCE.1);
                drop(paged);
                Packer::see_to(self);
            }
        }
        Reading(&self.0)
    }

    fn is_new(&self) -> bool {
        self.0.paged().is_some_and(|p| matches!(p.packed, Packed::NotYet))
    }

    /// Makes it small until somebody reads it again, unless somebody does so now.
    fn pack(&self) {
        if self.is_new() {
            let packed = {
                let text = self.read();
                compressed(text.as_bytes()).map_or(Packed::Never, Packed::As)
            };
            if let Some(mut paged) = self.0.paged() {
                paged.packed = packed;
            }
        }
        if let Some(own) = &self.0.own
            && let mut paged = own.state()
            && paged.readers == 0
            && !paged.away
            && matches!(paged.packed, Packed::As(_))
        {
            paged.away = true;
            // SAFETY: nobody reads it, and who comes to do so finds `away`.
            unsafe { own.pages.empty() };
        }
    }
}

impl From<&str> for ScriptText {
    fn from(text: &str) -> Self {
        Self::below(0, text)
    }
}

impl From<alloc::string::String> for ScriptText {
    fn from(text: alloc::string::String) -> Self {
        Self::below(0, &text)
    }
}

impl fmt::Debug for ScriptText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ScriptText({} bytes)", self.0.len)
    }
}

impl Inner {
    fn paged(&self) -> Option<MutexGuard<'_, Paged>> {
        self.own.as_ref().map(Own::state)
    }
}

impl Own {
    fn state(&self) -> MutexGuard<'_, Paged> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cold]
    fn unpack(&self, paged: &Paged) {
        let Packed::As(packed) = &paged.packed else { unreachable!("only a packed text goes away") };
        self.pages.refill();
        // SAFETY: the pages are the text's own, and nobody reads it while `state` is locked and says that it is away.
        let room = unsafe { NonNull::slice_from_raw_parts(self.pages.start(), self.pages.len()).as_mut() };
        let done = Decompress::new(false).decompress(packed, room, FlushDecompress::Finish);
        assert!(matches!(done, Ok(Status::StreamEnd)), "what was packed can be unpacked");
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if self.own.is_none() {
            // SAFETY: from `ScriptText::below`, and nobody has it any more.
            drop(unsafe { Box::from_raw(NonNull::slice_from_raw_parts(self.start, self.len).as_ptr()) });
        }
    }
}

/// A [`ScriptText`] that is there.
pub struct Reading<'t>(&'t Inner);

impl Deref for Reading<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        // SAFETY: a copy of a `str`, there and unchanged for as long as it has readers.
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.0.start.as_ptr(), self.0.len)) }
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        if let Some(mut paged) = self.0.paged() {
            paged.readers -= 1;
            paged.read = Instant::now();
        }
    }
}

/// Packs texts that nobody reads, on a thread that is there while there are such.
struct Packer {
    texts: Vec<Weak<Inner>>,
    running: bool,
}

static PACKER: Mutex<Packer> = Mutex::new(Packer { texts: Vec::new(), running: false });

impl Packer {
    /// The least time between two looks at the texts.
    const PAUSE: Duration = Duration::from_millis(500);

    fn get() -> MutexGuard<'static, Self> {
        PACKER.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn see_to(text: &ScriptText) {
        let mut packer = Self::get();
        packer.texts.push(Arc::downgrade(&text.0));
        if !packer.running {
            // Without a thread the texts stay as they are, until there is one.
            packer.running = std::thread::Builder::new().name("ScriptTexts".into()).spawn(Self::run).is_ok();
        }
    }

    fn run() {
        let mut pause = ScriptText::PATIENCE.0;
        loop {
            std::thread::sleep(pause.max(Self::PAUSE));
            // Not under the lock, as others wait for that to make texts.
            let mut texts = core::mem::take(&mut Self::get().texts);
            // New ones may come while this one sleeps.
            pause = ScriptText::PATIENCE.0;
            texts.retain(|text| {
                let Some(text) = text.upgrade().map(ScriptText) else { return false };
                let left = text.0.paged().map_or(Duration::ZERO, |p| p.left());
                if left.is_zero() {
                    text.pack();
                    // Somebody may have come to read it.
                    return !text.0.paged().is_none_or(|p| p.away || matches!(p.packed, Packed::Never));
                }
                pause = pause.min(left);
                true
            });
            let mut packer = Self::get();
            packer.texts.append(&mut texts);
            if packer.texts.is_empty() {
                packer.texts = Vec::new();
                packer.running = false;
                return;
            }
        }
    }
}

/// `text` in at most three quarters of its size.
fn compressed(text: &[u8]) -> Option<Pages> {
    let mut packed = Vec::with_capacity(text.len() / 4 * 3);
    let done = Compress::new(Compression::fast(), false).compress_vec(text, &mut packed, FlushCompress::Finish);
    matches!(done, Ok(Status::StreamEnd)).then(|| packed.as_slice().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_goes_and_comes_back_where_it_was() {
        let line = "function f(a, b) { return a + b } // \u{1F600}\n";
        let text = ScriptText::below(2, &line.repeat(2000));
        let first = text.read();
        let (at, name) = (first.as_ptr(), core::ptr::from_ref(&first[11..12]));
        text.pack();
        assert!(first.starts_with("\n\nfunction"), "somebody reads it");
        drop(first);
        for _ in 0..3 {
            text.pack();
            let again = text.read();
            assert_eq!(again.as_ptr(), at);
            assert_eq!(*again, alloc::format!("\n\n{}", line.repeat(2000)));
            // SAFETY: the text is there.
            assert_eq!(unsafe { &*name }, "f");
            assert!(text.holds(&again[5..6]) && !text.holds("f"));
        }
    }

    #[test]
    fn a_text_that_would_not_get_smaller_or_is_short_stays() {
        let mut seed = 1u32;
        let noise = core::iter::repeat_with(|| {
            seed = seed.wrapping_mul(0x915F_77F5).wrapping_add(1);
            char::from(b' ' + (seed >> 24) as u8 % 95)
        });
        for text in [noise.take(40_000).collect::<alloc::string::String>(), alloc::string::String::from("1"), alloc::string::String::new()] {
            let kept = ScriptText::from(&*text);
            kept.pack();
            assert!(!kept.is_new());
            assert_eq!(*kept.read(), *text);
        }
    }

    #[test]
    fn a_text_goes_by_itself_and_later_after_it_was_needed() {
        let text = ScriptText::from("let x = 1;\n".repeat(4000));
        let look = || text.0.paged().map(|p| (p.away, p.patience)).expect("it is long enough");
        let began = Instant::now();
        while !look().0 {
            assert!(began.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(began.elapsed() >= ScriptText::PATIENCE.0);
        assert!(text.read().starts_with("let x"));
        assert_eq!(look(), (false, ScriptText::PATIENCE.0 * 2));
    }

    #[test]
    fn many_threads_read_while_others_pack() {
        let line = "let x = 1;\n";
        let text = ScriptText::from(line.repeat(4000));
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| (0..200).for_each(|_| text.pack()));
                s.spawn(|| (0..200).for_each(|_| assert!(text.read().as_bytes().chunks(line.len()).all(|l| l == line.as_bytes()))));
            }
        });
    }
}
