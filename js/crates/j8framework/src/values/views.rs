//! Where the elements of typed arrays are, for machine code to reach them without a look at the objects.

use core::cell::Cell;

use crate::{BufferData, ElementKind, JsObject, ObjectKind, Scope};

std::thread_local! {
    /// Changes whenever objects of this thread or the bytes of one of its buffers may have moved or gone.
    static MOVES: Cell<u64> = const { Cell::new(1) };
}

/// Objects may have moved or gone.
pub(crate) fn moved() {
    bytes_moved();
    super::changed();
}

/// The bytes of a buffer may have moved or gone.
pub(crate) fn bytes_moved() {
    super::places::renumber(&MOVES);
}

/// The elements of the typed array at `object`, as long as `moves` is [`Views::moves`].
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct View {
    object: usize,
    bytes: usize,
    length: usize,
    moves: u64,
    kind: u64,
    _spare: [u64; 3],
}

/// The arrays used last, by address.
pub struct Views([Cell<View>; Self::SIZE]);

impl Default for Views {
    fn default() -> Self {
        Self([const { Cell::new(View { object: 0, bytes: 0, length: 0, moves: 0, kind: 0, _spare: [0; 3] }) }; Self::SIZE])
    }
}

impl Views {
    /// Two arrays of one loop at the same place take turns there, and each element of either costs a whole step. With 32 places that happened to
    /// every other loop over six arrays.
    pub const SIZE: usize = 1 << 10;
    pub const VIEW: usize = size_of::<View>();
    pub const OBJECT: usize = core::mem::offset_of!(View, object);
    pub const BYTES: usize = core::mem::offset_of!(View, bytes);
    pub const LENGTH: usize = core::mem::offset_of!(View, length);
    pub const MOVES: usize = core::mem::offset_of!(View, moves);
    pub const KIND: usize = core::mem::offset_of!(View, kind);
    /// The view of an object is at its address shifted right by the one, exclusive or by the other.
    pub const SHIFTS: [u32; 2] = [4, 9];

    /// The number to compare that of a view with, on this thread and as long as it runs.
    pub fn moves() -> *const u64 {
        MOVES.with(Cell::as_ptr)
    }

    /// Keeps where the elements of `o` are, if they are numbers in memory that only this thread uses, and gives the address of that view.
    pub fn keep(&self, o: JsObject<'_>) -> Option<*const ()> {
        let (kind, view) = Scope::typed_array(o)?;
        let buffer = view.buffer.borrow();
        let ObjectKind::ArrayBuffer(data) = &buffer.kind else { return None };
        let (bytes, length) = Self::elements(data, kind, view.offset, view.length)?;
        let object = o.as_ptr().addr();
        let [first, second] = Self::SHIFTS;
        let place = &self.0[((object >> first) ^ (object >> second)) % Self::SIZE];
        place.set(View { object, bytes, length, moves: MOVES.get(), kind: kind as u64, ..View::default() });
        Some(core::ptr::from_ref(place).cast())
    }

    fn elements(data: &BufferData, kind: ElementKind, offset: usize, length: Option<usize>) -> Option<(usize, usize)> {
        if data.shared || data.is_immutable() {
            return None;
        }
        let bytes = data.bytes()?.get(offset..)?;
        let room = bytes.len() / kind.size();
        let length = length.unwrap_or(room);
        (length <= room).then(|| (bytes.as_ptr().expose_provenance(), length))
    }
}
