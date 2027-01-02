use alloc::borrow::Cow;
use alloc::string::String;
use alloc::sync::Arc;
use core::cell::Cell;
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};

use crate::{Collect, Mutation, ScopeLocal};

const INLINE: usize = 22;

#[derive(Clone, Collect)]
#[collect(require_static)]
pub struct SmallStr(Repr);

#[derive(Clone)]
enum Repr {
    Inline { len: u8, bytes: [u8; INLINE] },
    Heap(Arc<str>),
}

const _: () = assert!(core::mem::size_of::<SmallStr>() == 24, "a string is three words");

impl SmallStr {
    #[inline]
    pub fn byte_len(&self) -> usize {
        match &self.0 {
            Repr::Inline { len, .. } => usize::from(*len),
            Repr::Heap(s) => s.len(),
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Inline { len, bytes } => unsafe { core::str::from_utf8_unchecked(&bytes[..usize::from(*len)]) },
            Repr::Heap(s) => s,
        }
    }
}

impl core::ops::Deref for SmallStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl core::borrow::Borrow<str> for SmallStr {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for SmallStr {
    fn from(s: &str) -> Self {
        match u8::try_from(s.len()) {
            Ok(len) if s.len() <= INLINE => {
                let mut bytes = [0; INLINE];
                bytes[..s.len()].copy_from_slice(s.as_bytes());
                Self(Repr::Inline { len, bytes })
            }
            _ => Self(Repr::Heap(Arc::from(s))),
        }
    }
}

pub struct Pieces {
    to: *mut u8,
    len: usize,
    at: usize,
}

impl Pieces {
    pub fn push(&mut self, piece: &str) {
        assert!(piece.len() <= self.len - self.at, "a piece runs past the announced length");
        unsafe { core::ptr::copy_nonoverlapping(piece.as_ptr(), self.to.add(self.at), piece.len()) };
        self.at += piece.len();
    }

    pub fn push_swapped(&mut self, piece: &str, from: u8, to: u8) {
        assert!(from.is_ascii() && to.is_ascii(), "only ASCII bytes are swapped, which keeps UTF-8 well formed");
        assert!(piece.len() <= self.len - self.at, "a piece runs past the announced length");
        let out = unsafe { core::slice::from_raw_parts_mut(self.to.add(self.at).cast::<core::mem::MaybeUninit<u8>>(), piece.len()) };
        for (o, &b) in out.iter_mut().zip(piece.as_bytes()) {
            o.write(if b == from { to } else { b });
        }
        self.at += piece.len();
    }
}

impl SmallStr {
    pub fn build(len: usize, fill: impl FnOnce(&mut Pieces)) -> Self {
        match Self::try_build(len, |out| {
            fill(out);
            Ok::<(), core::convert::Infallible>(())
        }) {
            Ok(built) => built,
            Err(never) => match never {},
        }
    }

    /// As [`SmallStr::build`] for a fill that can fail part way through (a search it runs is stopped): the text
    /// written so far is dropped and the error returned.
    pub fn try_build<E>(len: usize, fill: impl FnOnce(&mut Pieces) -> Result<(), E>) -> Result<Self, E> {
        if let Ok(n) = u8::try_from(len)
            && len <= INLINE
        {
            let mut bytes = [0; INLINE];
            let mut pieces = Pieces { to: bytes.as_mut_ptr(), len, at: 0 };
            fill(&mut pieces)?;
            assert!(pieces.at == len, "the pieces add up to the announced length");
            return Ok(Self(Repr::Inline { len: n, bytes }));
        }
        let mut buf = Arc::<[u8]>::new_uninit_slice(len);
        let to = Arc::get_mut(&mut buf).expect("a fresh buffer").as_mut_ptr().cast::<u8>();
        let mut pieces = Pieces { to, len, at: 0 };
        fill(&mut pieces)?;
        assert!(pieces.at == len, "the pieces add up to the announced length");
        let raw = Arc::into_raw(unsafe { buf.assume_init() });
        Ok(Self(Repr::Heap(unsafe { Arc::from_raw(raw as *const str) })))
    }
}

impl fmt::Debug for SmallStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq for SmallStr {
    #[inline]
    fn eq(&self, o: &Self) -> bool {
        self.byte_len() == o.byte_len() && self.as_str() == o.as_str()
    }
}

impl Eq for SmallStr {}

impl PartialOrd for SmallStr {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for SmallStr {
    fn cmp(&self, o: &Self) -> Ordering {
        self.as_str().cmp(o.as_str())
    }
}

impl Hash for SmallStr {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.as_str().hash(h);
    }
}

/// How many UTF-16 code units the UTF-8 text `bytes` has: one for every byte that starts a character, and two for those that start with four ones.
pub(crate) fn units_in(bytes: &[u8]) -> usize {
    const PART: usize = 64;
    /// One in each byte.
    const ONES: u64 = u64::MAX / 0xFF;
    let count = |part: &[u8]| part.iter().fold(0_u8, |n, &b| n + u8::from(b & 0xC0 != 0x80) + u8::from(b >= 0xF0));
    // The same for eight bytes, as one number with the count of each in its byte. Multiplying adds them up in the highest.
    let count_eight = |part: &[u8; 8]| {
        let w = u64::from_le_bytes(*part);
        let goes_on = w >> 7 & !(w >> 6) & ONES;
        let has_two_units = w >> 7 & w >> 6 & w >> 5 & w >> 4 & ONES;
        ((ONES - goes_on + has_two_units).wrapping_mul(ONES) >> 56) as usize
    };
    // At most two for each byte, so that those of a part fit into a byte: the processor then counts many at once.
    let (parts, rest) = bytes.as_chunks::<PART>();
    // Most texts are shorter than a part, and what is left after the last is as long as most texts.
    let (eights, rest) = rest.as_chunks();
    parts.iter().map(|part| usize::from(count(part))).sum::<usize>() + eights.iter().map(count_eight).sum::<usize>() + usize::from(count(rest))
}

/// Writes ASCII letters as code units, as many as there is room for.
fn widen_ascii(to: &mut [MaybeUninit<u16>], from: &[u8]) {
    const PART: usize = 8;
    let n = to.len().min(from.len());
    let ((to, to_rest), (from, from_rest)) = (to[..n].as_chunks_mut::<PART>(), from[..n].as_chunks::<PART>());
    for (to, from) in to.iter_mut().zip(from) {
        for (to, &b) in to.iter_mut().zip(from) {
            to.write(u16::from(b));
        }
    }
    for (to, &b) in to_rest.iter_mut().zip(from_rest) {
        to.write(u16::from(b));
    }
}

/// Writes the code units of `text`, or as many as there is room for. Returns how many.
fn write_wide(to: &mut [MaybeUninit<u16>], text: &str) -> usize {
    const PART: usize = 16;
    let bytes = text.as_bytes();
    let (mut at, mut n) = (0, 0);
    while at < bytes.len() {
        if let (Some(part), Some(room)) = (bytes[at..].first_chunk::<PART>(), to.get_mut(n..n + PART))
            && part.is_ascii()
        {
            for (to, &b) in room.iter_mut().zip(part) {
                to.write(u16::from(b));
            }
            (at, n) = (at + PART, n + PART);
            continue;
        }
        // Then one after the other for about as many bytes. The text is well-formed, so all bytes of a character are there.
        let end = bytes.len().min(at + PART);
        while at < end {
            let next = |i: usize| u32::from(bytes.get(at + i).copied().unwrap_or_default() & 0x3F);
            let first = bytes[at];
            let (c, len) = match first {
                0..0x80 => (u32::from(first), 1),
                0x80..0xE0 => (u32::from(first & 0x1F) << 6 | next(1), 2),
                0xE0..0xF0 => (u32::from(first & 0x0F) << 12 | next(1) << 6 | next(2), 3),
                0xF0.. => (u32::from(first & 0x07) << 18 | next(1) << 12 | next(2) << 6 | next(3), 4),
            };
            at += len;
            let mut put = |unit: u32| {
                let Some(to) = to.get_mut(n) else { return false };
                to.write(unit as u16);
                n += 1;
                true
            };
            let fits = if len == 4 { put(0xD800 + ((c - 0x1_0000) >> 10)) && put(0xDC00 + (c & 0x3FF)) } else { put(c) };
            if !fits {
                return n;
            }
        }
    }
    n
}

const EXTEND_MIN: usize = 128;

/// Room kept past a string that `+` may extend in place: as much as the string holds, but at most this much, so a long string asks for little more than it needs.
const EXTEND_SLACK_MAX: usize = 16 << 20;

/// The longest JS string, in UTF-16 code units (V8's limit, 2^29 - 24). Making a longer one throws a RangeError ("Invalid string length").
pub const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

/// A string could not be made: it would be longer than [`MAX_STRING_LENGTH`], or the heap could not hold it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringTooLong;

/// The text of a new JS string built piece by piece in Rust. A piece that would make it longer than [`MAX_STRING_LENGTH`] code units is refused
/// before the text grows, so a builder never holds much more than the longest string it may return.
#[derive(Default)]
pub struct TextBuilder {
    text: String,
    /// All of the text instead, once a piece had half of a surrogate pair.
    wide: Option<Vec<u16>>,
    units: usize,
}

impl TextBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_str(&mut self, piece: &str) -> Result<(), StringTooLong> {
        let units = if piece.is_ascii() { piece.len() } else { units_in(piece.as_bytes()) };
        self.grow(units)?;
        match &mut self.wide {
            Some(wide) => wide.extend(piece.encode_utf16()),
            None => self.text.push_str(piece),
        }
        Ok(())
    }

    /// A JS string's text: its code units are already counted.
    pub fn push_js(&mut self, piece: &JsStr<'_>) -> Result<(), StringTooLong> {
        self.grow(piece.utf16_len())?;
        if self.wide.is_none() && piece.lone_surrogates() {
            self.wide = Some(core::mem::take(&mut self.text).encode_utf16().collect());
        }
        match &mut self.wide {
            Some(wide) => wide.extend(piece.units().iter()),
            None => self.text.push_str(piece.as_str()),
        }
        Ok(())
    }

    pub fn push(&mut self, c: char) -> Result<(), StringTooLong> {
        self.push_str(c.encode_utf8(&mut [0; 4]))
    }

    fn grow(&mut self, units: usize) -> Result<(), StringTooLong> {
        self.units = self.units.checked_add(units).filter(|&n| n <= MAX_STRING_LENGTH).ok_or(StringTooLong)?;
        Ok(())
    }

    pub fn units(&self) -> usize {
        self.units
    }

    pub(crate) fn finish<'scope>(self, mc: &Mutation<'scope>) -> Result<ScopeLocal<'scope, JsStr<'scope>>, StringTooLong> {
        match &self.wide {
            Some(wide) => JsStr::try_alloc_units(mc, wide),
            None => JsStr::try_alloc(mc, &self.text),
        }
    }
}

const VIEW_MIN: usize = 32;

/// How many bytes of a text's buffer come before one of its code units: where the last part of a text that is not all ASCII began. Who reads
/// a long text cuts parts out of it one after another, and the next one does not count from the text's beginning again.
///
/// A buffer only ever grows at its end, and its address belongs to it until the next collection.
#[derive(Clone, Copy, Default)]
pub struct Counted {
    text: usize,
    generation: u64,
    units: usize,
    bytes: usize,
}

#[repr(C)]
#[derive(Collect)]
#[cfg_attr(all(target_os = "linux", feature = "crossheap"), derive(paragc::Shared))]
pub struct JsStr<'scope> {
    buf: Option<ScopeLocal<'scope, JsStr<'scope>>>,
    len: u32,
    units: u32,
    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    start: u32,
    // Only private heaps reuse the capacity field as the byte offset of a view.
    cap_or_start: u32,
    /// How many bytes of the buffer are taken. A view says here instead how many code units of the buffer are before it.
    used: AtomicU32,
}

#[cfg(not(all(target_os = "linux", feature = "crossheap")))]
const _: () = assert!(core::mem::size_of::<JsStr<'static>>() == 24);
#[cfg(all(target_os = "linux", feature = "crossheap"))]
const _: () = {
    use core::mem::{offset_of, size_of};

    assert!(size_of::<JsStr<'static>>() == 32);
    assert!(offset_of!(JsStr<'static>, buf) == 0);
    assert!(offset_of!(JsStr<'static>, len) == 8);
    assert!(offset_of!(JsStr<'static>, start) == 16);
    assert!(offset_of!(JsStr<'static>, cap_or_start) == 20);
    assert!(offset_of!(JsStr<'static>, used) == 24);
};
const _: () = assert!(core::mem::offset_of!(JsStr<'static>, units) == 12);
const _: () = assert!(JsStr::UNITS_OFFSET == 12);

type Tail<'a> = &'a mut [MaybeUninit<u8>];

impl<'scope> JsStr<'scope> {
    pub(crate) const UNITS_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, units);
    pub(crate) const LEN_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, len);
    pub(crate) const WHOLE_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, buf);
    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    pub(crate) const START_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, start);
    #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
    pub(crate) const START_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, cap_or_start);

    pub(crate) const CAPACITY_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, cap_or_start);
    pub(crate) const UNITS_BEFORE_OFFSET: usize = core::mem::offset_of!(JsStr<'static>, used);

    /// In the field for the capacity: the text has surrogates that are no pairs.
    pub(crate) const LONE: u32 = 1 << 31;

    fn capacity(&self) -> usize {
        debug_assert!(self.buf.is_none());
        (self.cap_or_start & !Self::LONE) as usize
    }

    /// Whether text of `bytes` bytes can be added to this one where it is, if that is ASCII or this one is not.
    pub(crate) fn has_room(&self, bytes: usize) -> bool {
        let own = self.buf.as_ref().map_or(self, |b| ScopeLocal::get(*b));
        let end = if self.buf.is_some() { self.view_start() + self.byte_len() } else { self.byte_len() };
        own.unit_ascii() == self.unit_ascii() && own.used.load(AtomicOrdering::Relaxed) as usize == end && own.capacity() - end >= bytes
    }

    /// The code units that there is room for: past its text there is as much for them as for bytes, of which each takes at least one.
    fn unit_capacity(&self) -> usize {
        self.utf16_len() + (self.capacity() - self.byte_len())
    }

    #[inline]
    pub fn lone_surrogates(&self) -> bool {
        self.buf.is_none() && self.cap_or_start & Self::LONE != 0
    }

    fn tail(&self) -> *const u8 {
        (&raw const *self).wrapping_add(1).cast()
    }

    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    fn view_start(&self) -> usize {
        self.start as usize
    }

    #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
    fn view_start(&self) -> usize {
        self.cap_or_start as usize
    }

    /// The code units of the buffer before this text.
    fn units_before(&self) -> usize {
        if self.buf.is_some() { self.used.load(AtomicOrdering::Relaxed) as usize } else { 0 }
    }

    #[inline]
    fn backing(this: ScopeLocal<'scope, Self>) -> (ScopeLocal<'scope, Self>, usize) {
        match this.buf {
            Some(b) => (b, this.view_start()),
            None => (this, 0),
        }
    }

    #[inline]
    pub fn byte_len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        let (tail, start) = match &self.buf {
            Some(b) => (ScopeLocal::get(*b).tail(), self.view_start()),
            None => (self.tail(), 0),
        };
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(tail.add(start), self.byte_len())) }
    }

    #[inline]
    pub fn unit_ascii(&self) -> bool {
        self.len == self.units
    }

    pub fn utf16_len(&self) -> usize {
        self.units as usize
    }

    /// As [`Self::utf16_len`], in the size that it is kept in.
    #[inline]
    pub fn length(&self) -> u32 {
        self.units
    }

    /// The code unit at `at`, if that takes no call: if the text is all ASCII, and there is one.
    #[expect(clippy::inline_always, reason = "for instructions that call nothing")]
    #[inline(always)]
    pub fn letter_near(&self, at: f64) -> Option<u8> {
        #[expect(clippy::cast_possible_truncation, reason = "past the end is past the end, and so is what is less than nothing")]
        let i = usize::try_from(at as i64).ok()?;
        if !self.unit_ascii() || at < 0.0 || at.is_nan() {
            return None;
        }
        self.as_str().as_bytes().get(i).copied()
    }

    pub fn code_unit(&self, i: usize) -> Option<u16> {
        self.units().get(i)
    }

    #[expect(clippy::cast_ptr_alignment)]
    pub fn wide(&self) -> Option<&[u16]> {
        if self.unit_ascii() {
            return None;
        }
        // Not all of the buffer's text is ASCII either, so it has the units.
        let own = self.buf.as_ref().map_or(self, |b| ScopeLocal::get(*b));
        Some(unsafe { core::slice::from_raw_parts(own.tail().add(own.capacity().next_multiple_of(2)).cast::<u16>().add(self.units_before()), self.utf16_len()) })
    }

    pub fn source_text(&self) -> String {
        if self.lone_surrogates() { HiddenSurrogates::hide(self.encode_utf16()) } else { String::from(self.as_str()) }
    }

    pub fn encode_utf16(&self) -> impl Iterator<Item = u16> + Clone + '_ {
        self.units().iter()
    }

    /// Which of two texts is first by their code units.
    pub fn order(&self, other: &JsStr<'_>) -> core::cmp::Ordering {
        match (self.units(), other.units()) {
            (Units::Ascii(x), Units::Ascii(y)) => x.cmp(y),
            (x, y) => x.iter().cmp(y.iter()),
        }
    }

    pub fn units(&self) -> Units<'_> {
        match self.wide() {
            Some(w) => Units::Wide(w),
            None => Units::Ascii(self.as_bytes()),
        }
    }

    #[inline]
    fn place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> ScopeLocal<'scope, Self> {
        Self::try_place(mc, s, tail, fill).unwrap_or_else(|e| panic!("a string's {tail} bytes: {e}"))
    }

    #[inline]
    fn try_place(mc: &Mutation<'scope>, s: Self, tail: usize, fill: impl FnOnce(Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, paragc::AllocError> {
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        return mc.gc_scope().try_alloc_shared_tail(s, tail, fill);
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        mc.gc_scope().try_alloc_tail(s, tail, fill)
    }

    /// Make a string of `len` bytes and `units` code units in a buffer of `cap` bytes, refused when it has more than `max_units` code units (the JS limit
    /// [`MAX_STRING_LENGTH`] for text a program builds) or does not fit the string header or the heap. Nothing is allocated when it is refused.
    fn try_own(mc: &Mutation<'scope>, len: usize, units: usize, cap: usize, lone: bool, max_units: usize, fill: impl FnOnce(Tail<'_>, Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        if units > max_units {
            return Err(StringTooLong);
        }
        let n = |x: usize| u32::try_from(x).ok().filter(|x| x & Self::LONE == 0).ok_or(StringTooLong);
        let wide = if len == units && !lone { 0 } else { units.checked_mul(2).ok_or(StringTooLong)? };
        // See `Self::unit_capacity`
        let wide_room = if wide == 0 { 0 } else { (cap - len).checked_mul(2).ok_or(StringTooLong)? };
        let head = if wide == 0 { cap } else { cap.next_multiple_of(2) };
        let mark = if lone { Self::LONE } else { 0 };
        let s = Self {
            buf: None,
            len: n(len)?,
            units: n(units)?,
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: 0,
            cap_or_start: n(cap)? | mark,
            used: AtomicU32::new(n(len)?),
        };
        let tail = head.checked_add(wide).and_then(|n| n.checked_add(wide_room)).ok_or(StringTooLong)?;
        Self::try_place(mc, s, tail, |t| {
            let (bytes, rest) = t.split_at_mut(head);
            fill(&mut bytes[..len], &mut rest[..wide]);
        })
        .map_err(|_| StringTooLong)
    }

    fn write(to: Tail<'_>, from: &[u8]) -> usize {
        let n = to.len().min(from.len());
        to[..n].write_copy_of_slice(&from[..n]);
        from.len()
    }

    /// The room for code units, which begins at an even offset of an aligned object.
    #[expect(clippy::cast_ptr_alignment, reason = "see above, and it is asserted")]
    fn as_units(room: Tail<'_>) -> &mut [MaybeUninit<u16>] {
        let start = room.as_mut_ptr().cast::<MaybeUninit<u16>>();
        assert!(room.is_empty() || start.is_aligned());
        // SAFETY: aligned, within the room, and what may be uninitialized may also be of any type
        unsafe { core::slice::from_raw_parts_mut(if room.is_empty() { core::ptr::dangling_mut() } else { start }, room.len() / 2) }
    }

    /// Writes as many of the units as there is room for, and returns how many bytes they took.
    fn write_units(to: Tail<'_>, from: Units<'_>) -> usize {
        let to = Self::as_units(to);
        let n = to.len().min(from.len());
        match from {
            Units::Ascii(bytes) => widen_ascii(to, bytes),
            Units::Wide(units) => {
                to[..n].write_copy_of_slice(&units[..n]);
            }
        }
        2 * n
    }

    pub fn alloc(mc: &Mutation<'scope>, s: &str) -> ScopeLocal<'scope, Self> {
        Self::alloc_known(mc, s, s.is_ascii())
    }

    /// How long the texts are, at most, that are the same string each time they are put together.
    pub(crate) const SHORT: usize = 64;

    pub(crate) fn alloc_known(mc: &Mutation<'scope>, s: &str, ascii: bool) -> ScopeLocal<'scope, Self> {
        Self::text(mc, s, ascii, usize::MAX).unwrap_or_else(|StringTooLong| panic!("a string of {} bytes cannot be made", s.len()))
    }

    /// As [`JsStr::alloc`] for text a program built: refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub(crate) fn try_alloc(mc: &Mutation<'scope>, s: &str) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        Self::text(mc, s, s.is_ascii(), MAX_STRING_LENGTH)
    }

    fn text(mc: &Mutation<'scope>, s: &str, ascii: bool, max_units: usize) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let units = if ascii { s.len() } else { units_in(s.as_bytes()) };
        Self::try_own(mc, s.len(), units, s.len(), false, max_units, |bytes, wide| {
            Self::write(bytes, s.as_bytes());
            write_wide(Self::as_units(wide), s);
        })
    }

    pub(crate) fn alloc_units(mc: &Mutation<'scope>, units: &[u16]) -> ScopeLocal<'scope, Self> {
        Self::units_text(mc, units, usize::MAX).unwrap_or_else(|StringTooLong| panic!("a string of {} code units cannot be made", units.len()))
    }

    /// As [`JsStr::alloc_units`] for text a program built: refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub(crate) fn try_alloc_units(mc: &Mutation<'scope>, units: &[u16]) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        Self::units_text(mc, units, MAX_STRING_LENGTH)
    }

    fn units_text(mc: &Mutation<'scope>, units: &[u16], max_units: usize) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        if units.len() > max_units {
            return Err(StringTooLong);
        }
        if units.iter().fold(0, |all, &u| all | u) < 0x80 {
            return Self::try_own(mc, units.len(), units.len(), units.len(), false, max_units, |bytes, _| {
                for (byte, &u) in bytes.iter_mut().zip(units) {
                    byte.write(u.to_le_bytes()[0]);
                }
            });
        }
        let surrogates = units.iter().fold(false, |any, u| any | (u & 0xF800 == 0xD800));
        let lone = surrogates && char::decode_utf16(units.iter().copied()).any(|c| c.is_err());
        let pairs = if surrogates { char::decode_utf16(units.iter().copied()).filter(|c| c.as_ref().is_ok_and(|c| c.len_utf16() == 2)).count() } else { 0 };
        // Each unit of a pair counts as three bytes here, and both are four; the replacement of a lone one has three.
        let len = units.iter().fold(0, |n, &u| n + 1 + usize::from(u >= 0x80) + usize::from(u >= 0x800)) - 2 * pairs;
        Self::try_own(mc, len, units.len(), len, lone, max_units, |bytes, wide| {
            let mut at = 0;
            let mut rest = units;
            while !rest.is_empty() {
                let ascii = rest.iter().position(|&u| u >= 0x80).unwrap_or(rest.len());
                let (run, other) = rest.split_at(ascii);
                for (byte, &u) in bytes[at..].iter_mut().zip(run) {
                    byte.write(u.to_le_bytes()[0]);
                }
                at += ascii;
                let end = other.iter().position(|&u| u < 0x80).unwrap_or(other.len());
                let (run, other) = other.split_at(end);
                let mut buffer = [0; 4];
                for c in char::decode_utf16(run.iter().copied()) {
                    at += Self::write(&mut bytes[at..], c.unwrap_or(char::REPLACEMENT_CHARACTER).encode_utf8(&mut buffer).as_bytes());
                }
                rest = other;
            }
            Self::write_units(wide, Units::Wide(units));
        })
    }

    pub fn slice_units(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, r: core::ops::Range<usize>, counted: &Cell<Counted>) -> ScopeLocal<'scope, Self> {
        if r.start == 0 && r.end == of.utf16_len() {
            return of;
        }
        match of.units() {
            Units::Ascii(b) => Self::alloc_known(mc, core::str::from_utf8(&b[r]).unwrap_or_default(), true),
            Units::Wide(w) => Self::wide_view(mc, of, w, &r, counted).unwrap_or_else(|| Self::alloc_units(mc, &w[r])),
        }
    }

    /// To count the bytes before a part takes about as long as to copy one of so many times fewer units.
    const COUNTED: usize = 16;

    /// The part `r` of `of`, whose units are `w`, as a view: if it is long enough, not too far from both ends and does not begin or end
    /// within a surrogate pair.
    fn wide_view(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, w: &[u16], r: &core::ops::Range<usize>, counted: &Cell<Counted>) -> Option<ScopeLocal<'scope, Self>> {
        let part = &w[r.clone()];
        if part.len() < VIEW_MIN || of.lone_surrogates() || part[0] & 0xFC00 == 0xDC00 || part[part.len() - 1] & 0xFC00 == 0xD800 {
            return None;
        }
        let (own, start) = Self::backing(of);
        let known = counted.get();
        let near = (known.text == own.as_ptr().addr() && known.generation == mc.generation())
            .then(|| Some((known.units.checked_sub(of.units_before()).filter(|&at| at <= w.len())?, known.bytes.checked_sub(start)?)))
            .flatten();
        // Places in `of` whose bytes are known: both ends, and where the last part of the same text began.
        let ends = [(0, 0), (w.len(), of.byte_len())];
        let from = Self::nearest(ends, near, r.start);
        if from.0.abs_diff(r.start) / Self::COUNTED > part.len() {
            return None;
        }
        let from = Self::bytes_before(w, from, r.start);
        let end = Self::bytes_before(w, Self::nearest(ends, Some((r.start, from)), r.end), r.end);
        let units_before = of.units_before() + r.start;
        counted.set(Counted { text: own.as_ptr().addr(), generation: mc.generation(), units: units_before, bytes: start + from });
        Some(Self::view_of(mc, own, [start + from, units_before], end - from, part.len()))
    }

    fn nearest(ends: [(usize, usize); 2], near: Option<(usize, usize)>, to: usize) -> (usize, usize) {
        let [first, last] = ends;
        [last].into_iter().chain(near).fold(first, |best, place| if place.0.abs_diff(to) < best.0.abs_diff(to) { place } else { best })
    }

    /// How many bytes the units of `w` before `to` take, counted from a `place` where that is known: its units and bytes.
    fn bytes_before(w: &[u16], place: (usize, usize), to: usize) -> usize {
        let (units, bytes) = place;
        if units <= to { bytes + Self::bytes_of(&w[units..to]) } else { bytes - Self::bytes_of(&w[to..units]) }
    }

    /// How many bytes `units` take, which have no half of a surrogate pair.
    fn bytes_of(units: &[u16]) -> usize {
        // Each half of a pair counts for two of its four bytes.
        let count = |units: &[u16]| units.iter().fold(0, |n: u16, &u| n + 1 + u16::from(u >= 0x80) + u16::from(u >= 0x800) - u16::from(u & 0xF800 == 0xD800));
        units.chunks(1 << 14).map(|units| usize::from(count(units))).sum()
    }

    pub fn concat(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> ScopeLocal<'scope, Self> {
        Self::try_concat(mc, a, b).unwrap_or_else(|StringTooLong| panic!("a string of {} bytes cannot be made", a.byte_len() + b.byte_len()))
    }

    /// `a + b`, refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    #[inline]
    pub(crate) fn try_concat(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        match (a.len, b.len) {
            (_, 0) => Ok(a),
            (0, _) => Ok(b),
            _ if a.unit_ascii() && b.unit_ascii() => Self::append(mc, a, b.as_bytes()),
            _ if !a.unit_ascii() && !a.lone_surrogates() && !b.lone_surrogates() => Self::append_wide(mc, a, b.units(), b.as_bytes()),
            _ => Self::join(mc, a.units(), b.units(), [a.as_bytes(), b.as_bytes()], a.lone_surrogates() || b.lone_surrogates()),
        }
    }

    /// `s` with ASCII text before or after it, refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    #[inline]
    pub(crate) fn try_concat_ascii(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8], extra_first: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        debug_assert!(extra.is_ascii(), "appended text is ASCII");
        match (extra.is_empty(), s.unit_ascii(), extra_first) {
            (true, ..) => Ok(s),
            (_, true, false) => Self::append(mc, s, extra),
            (_, true, true) => Self::join_ascii(mc, extra, s.as_bytes(), false),
            (_, false, false) if !s.lone_surrogates() => Self::append_wide(mc, s, Units::Ascii(extra), extra),
            (_, false, false) => Self::join(mc, s.units(), Units::Ascii(extra), [s.as_bytes(), extra], true),
            (_, false, true) => Self::join(mc, Units::Ascii(extra), s.units(), [extra, s.as_bytes()], s.lone_surrogates()),
        }
    }

    /// Two ASCII texts: in the room of the first one's buffer, or else in a new buffer that has room for the next.
    #[inline]
    fn append(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, extra: &[u8]) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let grows = s.byte_len() + extra.len() >= EXTEND_MIN;
        match grows.then(|| Self::extend(mc, s, extra)).flatten() {
            Some(longer) => Ok(longer),
            None => Self::join_ascii(mc, s.as_bytes(), extra, grows),
        }
    }

    /// `a + b` in the room of the buffer that `a` has, if both are ASCII and there is enough.
    #[inline]
    pub(crate) fn extended(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, b: ScopeLocal<'scope, Self>) -> Option<ScopeLocal<'scope, Self>> {
        let fits = a.unit_ascii() && b.unit_ascii() && b.len > 0 && a.byte_len() + b.byte_len() >= EXTEND_MIN;
        fits.then(|| Self::extend(mc, a, b.as_bytes())).flatten()
    }

    #[inline]
    fn join_ascii(mc: &Mutation<'scope>, a: &[u8], b: &[u8], room: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let total = a.len() + b.len();
        let fill = |bytes: Tail<'_>, _: Tail<'_>| {
            let at = Self::write(bytes, a);
            Self::write(&mut bytes[at..], b);
        };
        if room { Self::own_with_room(mc, total, fill) } else { Self::try_own(mc, total, total, total, false, MAX_STRING_LENGTH, fill) }
    }

    /// As [`Self::append`], for a text that is not ASCII. Neither has half a surrogate pair.
    fn append_wide(mc: &Mutation<'scope>, s: ScopeLocal<'scope, Self>, units: Units<'_>, bytes: &[u8]) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let total = s.byte_len() + bytes.len();
        let total_units = s.utf16_len() + units.len();
        if total < EXTEND_MIN || total_units > MAX_STRING_LENGTH {
            return Self::join(mc, s.units(), units, [s.as_bytes(), bytes], false);
        }
        if let Some(longer) = Self::extend_wide(mc, s, units, bytes) {
            return Ok(longer);
        }
        // Less room than for ASCII, as each byte of it takes three
        let cap = total.saturating_add((total / 2).min(EXTEND_SLACK_MAX)).min((Self::LONE - 1) as usize);
        let fill = |to: Tail<'_>, wide: Tail<'_>| {
            let at = Self::write(to, s.as_bytes());
            Self::write(&mut to[at..], bytes);
            let at = Self::write_units(wide, s.units());
            Self::write_units(&mut wide[at..], units);
        };
        Self::try_own(mc, total, total_units, cap, false, MAX_STRING_LENGTH, fill).or_else(|StringTooLong| Self::try_own(mc, total, total_units, total, false, MAX_STRING_LENGTH, fill))
    }

    /// As [`Self::extend`], for a text that is not ASCII.
    #[expect(clippy::cast_ptr_alignment, reason = "the units begin at an even offset of an aligned object")]
    fn extend_wide(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, units: Units<'_>, bytes: &[u8]) -> Option<ScopeLocal<'scope, Self>> {
        let (own, start) = Self::backing(a);
        let before = a.units_before();
        let (end, end_units) = (start + a.byte_len(), before + a.utf16_len());
        if own.lone_surrogates() || own.capacity().checked_sub(end)? < bytes.len() || own.unit_capacity().checked_sub(end_units)? < units.len() {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        unsafe {
            let tail = own.as_ptr().cast_mut().add(1).cast::<u8>();
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), tail.add(end), bytes.len());
            let wide = tail.add(own.capacity().next_multiple_of(2)).cast::<u16>().add(end_units);
            // Nobody reads there yet: `used` has just been moved past it, by this thread alone.
            Self::write_units(core::slice::from_raw_parts_mut(wide.cast(), 2 * units.len()), units);
        }
        Some(Self::view_of(mc, own, [start, before], a.byte_len() + bytes.len(), a.utf16_len() + units.len()))
    }

    /// Two texts of which one is not ASCII.
    #[inline(never)]
    fn join(mc: &Mutation<'scope>, a: Units<'_>, b: Units<'_>, bytes: [&[u8]; 2], lone: bool) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let units = a.len() + b.len();
        if units > MAX_STRING_LENGTH {
            return Err(StringTooLong);
        }
        if lone {
            return Self::try_alloc_units(mc, &a.iter().chain(b.iter()).collect::<Vec<u16>>());
        }
        let total = bytes[0].len() + bytes[1].len();
        Self::try_own(mc, total, units, total, false, MAX_STRING_LENGTH, |to, wide| {
            let at = Self::write(to, bytes[0]);
            Self::write(&mut to[at..], bytes[1]);
            let at = Self::write_units(wide, a);
            Self::write_units(&mut wide[at..], b);
        })
    }

    /// The `texts` one after another with `between` between them, refused past [`MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub(crate) fn try_join(mc: &Mutation<'scope>, texts: &[JoinPart<'_, 'scope>], between: &Self) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let gaps = texts.len().saturating_sub(1);
        let (mut len, mut units) = (between.byte_len().saturating_mul(gaps), between.utf16_len().saturating_mul(gaps));
        let mut lone = between.lone_surrogates();
        for text in texts {
            len = len.saturating_add(text.as_bytes().len());
            units = units.saturating_add(text.units().len());
            lone |= matches!(text, JoinPart::Text(t) if t.lone_surrogates());
        }
        if units > MAX_STRING_LENGTH {
            return Err(StringTooLong);
        }
        let gap = |i: usize| (i > 0).then_some(JoinPart::Text(between));
        let all = || texts.iter().enumerate().flat_map(|(i, &text)| gap(i).into_iter().chain([text]));
        if lone {
            return Self::try_alloc_units(mc, &all().flat_map(|text| text.units().iter()).collect::<Vec<u16>>());
        }
        Self::try_own(mc, len, units, len, false, MAX_STRING_LENGTH, |bytes, wide| {
            let mut at = 0;
            let bare = between.byte_len() == 0;
            for (i, text) in texts.iter().enumerate() {
                if i > 0 && !bare {
                    at += Self::write(&mut bytes[at..], between.as_bytes());
                }
                at += Self::write(&mut bytes[at..], text.as_bytes());
            }
            if !wide.is_empty() {
                let mut at = 0;
                for text in all() {
                    at += Self::write_units(&mut wide[at..], text.units());
                }
            }
        })
    }

    /// See [`Scope::replace_places`](crate::Scope::replace_places).
    pub(crate) fn try_replace(mc: &Mutation<'scope>, text: &Self, places: &[usize], old: &Self, with: &Self) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let (all, n) = (text.as_bytes(), places.len());
        let swapped = |of: usize, old: usize, with: usize| with.checked_mul(n).and_then(|more| more.checked_add(of.checked_sub(old.checked_mul(n)?)?)).ok_or(StringTooLong);
        let len = swapped(all.len(), old.byte_len(), with.byte_len())?;
        let units = swapped(text.utf16_len(), old.utf16_len(), with.utf16_len())?;
        if units > MAX_STRING_LENGTH {
            return Err(StringTooLong);
        }
        Self::try_own(mc, len, units, len, false, MAX_STRING_LENGTH, |bytes, wide| {
            let (mut at, mut end) = (0, 0);
            for &place in places {
                at += Self::write(&mut bytes[at..], &all[end..place]);
                at += Self::write(&mut bytes[at..], with.as_bytes());
                end = place + old.byte_len();
            }
            at += Self::write(&mut bytes[at..], &all[end..]);
            assert_eq!(at, len);
            if wide.is_empty() {
                return;
            }
            let (from, put) = (text.units(), with.units());
            let (mut at, mut end, mut read) = (0, 0, 0);
            for &place in places {
                let piece = units_in(&all[end..place]);
                at += Self::write_units(&mut wide[2 * at..], from.after(read).first(piece)) / 2;
                at += Self::write_units(&mut wide[2 * at..], put) / 2;
                end = place + old.byte_len();
                read += piece + old.utf16_len();
            }
            at += Self::write_units(&mut wide[2 * at..], from.after(read)) / 2;
            assert_eq!(at, units);
        })
    }

    /// A string that `+` may extend in place later: with room past its text ([`EXTEND_SLACK_MAX`] at most), or without when the heap cannot hold the room.
    fn own_with_room(mc: &Mutation<'scope>, total: usize, fill: impl Fn(Tail<'_>, Tail<'_>)) -> Result<ScopeLocal<'scope, Self>, StringTooLong> {
        let cap = total.saturating_add(total.min(EXTEND_SLACK_MAX)).min((Self::LONE - 1) as usize);
        Self::try_own(mc, total, total, cap, false, MAX_STRING_LENGTH, &fill).or_else(|StringTooLong| Self::try_own(mc, total, total, total, false, MAX_STRING_LENGTH, fill))
    }

    /// `a` with the ASCII text `bytes` after it, written into the room of its own buffer when that has it. Both are ASCII.
    #[inline]
    fn extend(mc: &Mutation<'scope>, a: ScopeLocal<'scope, Self>, bytes: &[u8]) -> Option<ScopeLocal<'scope, Self>> {
        if a.byte_len() + bytes.len() > MAX_STRING_LENGTH {
            return None;
        }
        let (own, start) = Self::backing(a);
        let end = start + a.byte_len();
        // An ASCII part of another text: that has units to write too.
        if !own.unit_ascii() {
            return None;
        }
        if own.capacity().checked_sub(end)? < bytes.len() {
            return None;
        }
        let (from, to) = (u32::try_from(end).ok()?, u32::try_from(end + bytes.len()).ok()?);
        own.used.compare_exchange(from, to, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed).ok()?;
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), own.as_ptr().cast_mut().add(1).cast::<u8>().add(end), bytes.len()) };
        Some(Self::view(mc, own, start, a.byte_len() + bytes.len()))
    }

    #[inline]
    fn view(mc: &Mutation<'scope>, own: ScopeLocal<'scope, Self>, start: usize, len: usize) -> ScopeLocal<'scope, Self> {
        Self::view_of(mc, own, [start, start], len, len)
    }

    #[inline]
    fn view_of(mc: &Mutation<'scope>, own: ScopeLocal<'scope, Self>, [start, units_before]: [usize; 2], len: usize, units: usize) -> ScopeLocal<'scope, Self> {
        let n = |x: usize| u32::try_from(x).expect("a string is shorter than 4 GiB");
        let view = Self {
            buf: Some(own),
            len: n(len),
            units: n(units),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            start: n(start),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            cap_or_start: 0,
            #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
            cap_or_start: n(start),
            used: AtomicU32::new(n(units_before)),
        };
        Self::place(mc, view, 0, |_| {})
    }

    pub fn piece(mc: &Mutation<'scope>, of: ScopeLocal<'scope, Self>, piece: &str) -> ScopeLocal<'scope, Self> {
        let text = of.as_str();
        let at = piece.as_ptr().addr().checked_sub(text.as_ptr().addr()).filter(|&at| at + piece.len() <= text.len());
        match at {
            Some(_) if piece.len() == text.len() => of,
            Some(at) if of.unit_ascii() && piece.len() >= VIEW_MIN => {
                let (own, start) = Self::backing(of);
                Self::view(mc, own, start + at, piece.len())
            }
            _ => Self::alloc_known(mc, piece, of.unit_ascii()),
        }
    }
}

impl core::ops::Deref for JsStr<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl core::borrow::Borrow<str> for JsStr<'_> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for JsStr<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq for JsStr<'_> {
    #[inline]
    fn eq(&self, o: &Self) -> bool {
        if self.lone_surrogates() || o.lone_surrogates() {
            return self.lone_surrogates() == o.lone_surrogates() && self.wide() == o.wide();
        }
        self.len == o.len && self.as_str() == o.as_str()
    }
}

impl Eq for JsStr<'_> {}

impl PartialOrd for JsStr<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for JsStr<'_> {
    fn cmp(&self, o: &Self) -> Ordering {
        if self.unit_ascii() && o.unit_ascii() {
            return self.as_str().cmp(o.as_str());
        }
        self.units().iter().cmp(o.units().iter())
    }
}

impl Hash for JsStr<'_> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self.wide().filter(|_| self.lone_surrogates()) {
            Some(w) => w.hash(h),
            None => self.as_str().hash(h),
        }
    }
}

pub struct HiddenSurrogates;

impl HiddenSurrogates {
    const BASE: u32 = 0x10_F800;
    const SURROGATES: u32 = 0x800;
    const FIRST: u32 = 0xD800;

    fn hidden(c: char) -> Option<u16> {
        let v = u32::from(c).checked_sub(Self::BASE).filter(|&v| v < Self::SURROGATES)?;
        u16::try_from(v + Self::FIRST).ok()
    }

    pub fn hide(units: impl Iterator<Item = u16>) -> String {
        char::decode_utf16(units).map(|c| c.unwrap_or_else(|e| char::from_u32(Self::BASE + u32::from(e.unpaired_surrogate()) - Self::FIRST).unwrap_or(char::REPLACEMENT_CHARACTER))).collect()
    }

    pub fn reveal(text: &str) -> Option<alloc::vec::Vec<u16>> {
        if !text.chars().any(|c| Self::hidden(c).is_some()) {
            return None;
        }
        let mut out = alloc::vec::Vec::with_capacity(text.len());
        for c in text.chars() {
            match Self::hidden(c) {
                Some(u) => out.push(u),
                None => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
            }
        }
        Some(out)
    }
}

#[derive(Clone, Copy)]
pub enum Units<'a> {
    Ascii(&'a [u8]),
    Wide(&'a [u16]),
}

/// One of the texts that [`Scope::join_strings`](crate::Scope::join_strings) puts one after another.
#[derive(Clone, Copy)]
pub enum JoinPart<'a, 'scope> {
    Text(&'a JsStr<'scope>),
    Ascii(&'a str),
}

impl<'a> JoinPart<'a, '_> {
    fn as_bytes(self) -> &'a [u8] {
        match self {
            JoinPart::Text(t) => t.as_bytes(),
            JoinPart::Ascii(t) => t.as_bytes(),
        }
    }

    fn units(self) -> Units<'a> {
        match self {
            JoinPart::Text(t) => t.units(),
            JoinPart::Ascii(t) => Units::Ascii(t.as_bytes()),
        }
    }
}

impl<'a> Units<'a> {
    pub fn len(self) -> usize {
        match self {
            Units::Ascii(b) => b.len(),
            Units::Wide(w) => w.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// The units from `i` on, none past the end. Skipping in [`Self::iter`] would read all those before it.
    fn after(self, i: usize) -> Self {
        match self {
            Units::Ascii(b) => Units::Ascii(b.get(i..).unwrap_or_default()),
            Units::Wide(w) => Units::Wide(w.get(i..).unwrap_or_default()),
        }
    }

    /// At most the first `n` units.
    fn first(self, n: usize) -> Self {
        match self {
            Units::Ascii(b) => Units::Ascii(b.get(..n).unwrap_or(b)),
            Units::Wide(w) => Units::Wide(w.get(..n).unwrap_or(w)),
        }
    }

    pub fn get(self, i: usize) -> Option<u16> {
        match self {
            Units::Ascii(b) => b.get(i).map(|&c| u16::from(c)),
            Units::Wide(w) => w.get(i).copied(),
        }
    }

    /// As UTF-16, without a copy if the text is kept so.
    pub fn to_wide(self) -> Cow<'a, [u16]> {
        match self {
            Units::Ascii(b) => b.iter().map(|&c| u16::from(c)).collect(),
            Units::Wide(w) => Cow::Borrowed(w),
        }
    }

    pub fn to_vec(self) -> Vec<u16> {
        match self {
            Units::Ascii(b) => b.iter().map(|&c| u16::from(c)).collect(),
            Units::Wide(w) => w.to_vec(),
        }
    }
}

impl<'a> Units<'a> {
    pub fn iter(self) -> impl Iterator<Item = u16> + Clone + 'a {
        let (ascii, wide) = match self {
            Units::Ascii(b) => (b, &[][..]),
            Units::Wide(w) => (&[][..], w),
        };
        ascii.iter().map(|&c| u16::from(c)).chain(wide.iter().copied())
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;

    use super::JsStr;
    use crate::{Heap, Mutation};

    fn with_heap(f: impl FnOnce(&Mutation<'_>)) {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                f(&mc);
            });
        });
    }

    fn ascii<'scope>(mc: &Mutation<'scope>, n: usize, byte: u8) -> crate::ScopeLocal<'scope, JsStr<'scope>> {
        JsStr::alloc_known(mc, core::str::from_utf8(&alloc::vec![byte; n]).expect("one ASCII byte"), true)
    }

    #[test]
    fn units_are_those_of_the_standard_library() {
        const PIECES: [&str; 8] = ["a", "0123456789abcdef", "é", "ß ", "漢字", "\u{ffff}", "😀", "\u{10ffff}x"];
        let mut seed = 1_u32;
        for round in 0..3000 {
            let mut text = alloc::string::String::new();
            for _ in 0..round % 40 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                text.push_str(PIECES[(seed >> 16) as usize % PIECES.len()]);
            }
            let right: alloc::vec::Vec<u16> = text.encode_utf16().collect();
            assert_eq!(super::units_in(text.as_bytes()), right.len());
            for room in [right.len(), right.len() + 3, right.len() / 2] {
                let mut to = alloc::vec![core::mem::MaybeUninit::new(7); room];
                let n = super::write_wide(&mut to, &text);
                assert_eq!(n, right.len().min(room));
                let made: alloc::vec::Vec<u16> = to[..n].iter().map(|u| unsafe { u.assume_init() }).collect();
                assert_eq!(made, right[..n]);
            }
        }
    }

    #[test]
    fn concat_ascii_matches_concat_including_lone_surrogates() {
        with_heap(|mc| {
            let left = JsStr::alloc(mc, "é");
            let digits = JsStr::alloc(mc, "21");
            let joined = JsStr::try_concat_ascii(mc, left, b"21", false).expect("within the limit");
            assert_eq!(&*joined, &*JsStr::concat(mc, left, digits), "ASCII digits after a non-ASCII string");
            let before = JsStr::try_concat_ascii(mc, left, b"21", true).expect("within the limit");
            assert_eq!(&*before, &*JsStr::concat(mc, digits, left), "ASCII digits before a non-ASCII string");
            let high = JsStr::alloc_units(mc, &[0xD800]);
            let low = JsStr::alloc_units(mc, &[0xDE00]);
            let pair = JsStr::concat(mc, high, low);
            assert!(!pair.lone_surrogates(), "a split surrogate pair is one code point");
            assert_eq!(pair.utf16_len(), 2, "the pair is two units");
            assert_eq!((pair.code_unit(0), pair.code_unit(1)), (Some(0xD800), Some(0xDE00)), "the units stay the surrogate pair");
            assert_eq!(pair.as_str().chars().count(), 1, "the pair is one scalar");
            let held = JsStr::try_concat_ascii(mc, high, b"A", false).expect("within the limit");
            assert_eq!(&*held, &*JsStr::concat(mc, high, JsStr::alloc(mc, "A")), "a digit cannot complete a lone surrogate");
            assert!(held.lone_surrogates(), "the high surrogate is still lone");
            let grown = JsStr::concat(mc, JsStr::concat(mc, JsStr::alloc(mc, "ab"), high), low);
            assert!(!grown.lone_surrogates(), "a high surrogate at the end of one piece joins the next low surrogate");
            assert_eq!(grown.as_str(), "ab\u{10200}", "D800 DE00 is U+10200");
        });
    }

    #[test]
    fn long_appends_keep_spare_and_prepends_stay_exact() {
        with_heap(|mc| {
            let short = JsStr::concat(mc, JsStr::alloc(mc, "hi"), JsStr::alloc(mc, "!"));
            assert_eq!(short.capacity(), short.byte_len(), "a short result is exact");
            let fresh = ascii(mc, 200, b'x');
            let doubled = JsStr::concat(mc, fresh, JsStr::alloc(mc, "b"));
            assert_eq!(doubled.capacity(), doubled.byte_len() * 2, "a long ASCII append keeps spare");
            assert_eq!(doubled.as_str(), &("x".repeat(200) + "b"), "the doubled result is the concatenation");
            let head = ascii(mc, 100, b'a');
            let tail = ascii(mc, 60, b'b');
            let owned = JsStr::concat(mc, head, tail);
            assert!(owned.capacity() >= owned.byte_len() * 2, "the first long join has spare");
            let extended = JsStr::concat(mc, owned, JsStr::alloc(mc, "c"));
            assert_eq!(extended.as_str(), &("a".repeat(100) + &"b".repeat(60) + "c"), "the spare is claimed by the next append");
            let forked = JsStr::concat(mc, owned, JsStr::alloc(mc, "!"));
            assert!(forked.capacity() >= forked.byte_len() * 2, "a forked append still keeps spare for whoever holds the result");
            assert_eq!(forked.as_str(), &("a".repeat(100) + &"b".repeat(60) + "!"), "the fork is the prefix plus the new piece");
            assert_eq!(owned.as_str(), &("a".repeat(100) + &"b".repeat(60)), "the prefix is unchanged");
            let same = ascii(mc, 80, b'q');
            let doubled_self = JsStr::concat(mc, same, same);
            assert_eq!(doubled_self.as_str(), "q".repeat(160), "appending a string to itself copies both halves");
            let prefix = ascii(mc, 180, b'm');
            let one = JsStr::concat(mc, prefix, JsStr::alloc(mc, "a"));
            let other = JsStr::concat(mc, prefix, JsStr::alloc(mc, "b"));
            assert_eq!(one.as_str(), &("m".repeat(180) + "a"), "the first continuation");
            assert_eq!(other.as_str(), &("m".repeat(180) + "b"), "the second continuation of the same prefix");
            let pre = JsStr::try_concat_ascii(mc, fresh, b"n", true).expect("within the limit");
            assert_eq!(pre.capacity(), pre.byte_len(), "a prepend has no spare an append could not claim");
            assert_eq!(pre.as_str(), &("n".to_owned() + &"x".repeat(200)), "the digits come first");
        });
    }
}
