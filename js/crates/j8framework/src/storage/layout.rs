use paragc::Tlab;

use crate::{Closure, Env, Object, Props, ValueCell};

pub struct Layout;

impl Layout {
    pub const OBJECT_PROTO: usize = Object::PROTO_OFFSET;
    pub const ARRAY_LEN: usize = Object::ELEMENTS_OFFSET + crate::ValueArray::LEN_OFFSET;
    pub const ARRAY_ROOT: usize = Object::ELEMENTS_OFFSET + crate::ValueArray::ROOT_OFFSET;
    pub(crate) const NODE_TAIL_META: usize = crate::Store::TAIL_META;
    pub const OBJECT_CALL: usize = Object::CALL_OFFSET;
    pub const OBJECT_CLASS: usize = Object::CLASS_OFFSET;
    pub const OBJECT_FLAGS: usize = Object::FLAGS_OFFSET;
    /// Two of the flags: the object gets no more properties, or it is to be known if it does.
    pub const OBJECT_CLOSED: u8 = Object::FLAG_NON_EXTENSIBLE | Object::FLAG_WATCHED;
    pub const OBJECT_PLAIN_BIT: u8 = Object::PLAIN_BIT;
    /// All its properties are where those of an ordinary object are, whatever their names: it is no array, text or `arguments`.
    pub const OBJECT_ORDINARY_BIT: u8 = Object::ORDINARY_BIT;
    pub const OBJECT_CALLABLE_BIT: u8 = Object::CALLABLE_BIT;
    pub const OBJECT_ARRAY_BIT: u8 = Object::ARRAY_BIT;
    /// It has properties with symbols for names.
    pub const OBJECT_SYMBOLS_BIT: u8 = Object::SYMBOLS_BIT;
    /// The least `length` of an array, if it has fewer elements.
    pub const ARRAY_SPARSE_LEN: usize = Object::SPARSE_OFFSET;
    pub const OBJECT_SHAPE: usize = Object::PROPS_OFFSET + Props::SHAPE_OFFSET;
    /// The shape that the first property of objects with this prototype starts from.
    pub const OBJECT_ROOT: usize = Object::ROOT_OFFSET;
    pub const OBJECT_STORE: usize = Object::PROPS_OFFSET + Props::STORE_OFFSET;
    pub const OBJECT_DICT: usize = Object::PROPS_OFFSET + Props::DICT_OFFSET;
    pub const OBJECT_INLINE: usize = Object::PROPS_OFFSET + Props::INLINE_OFFSET;
    pub const INLINE_PROPS: usize = Props::INLINE;
    /// Whether what the heap refers to is written like any other memory, with nothing to tell the collector.
    pub const PLAIN_WRITES: bool = cfg!(feature = "whole");
    /// The bytes from what the entry of a handle refers to (its first word) to the object.
    pub const HANDLE_TO_DATA: usize = paragc::HANDLE_TO_DATA;
    /// Where memory for objects is taken from: see [`Tlab`].
    pub const ROOM_CURSOR: usize = Tlab::CURSOR;
    pub const ROOM_LIMIT: usize = Tlab::LIMIT;
    pub const ROOM_BLOCK: usize = Tlab::BLOCK;
    pub const ROOM_STARTS: usize = Tlab::STARTS;
    pub const ROOM_HEADER: usize = Tlab::HEADER;
    pub const OBJECT_OWNER: usize = Object::OWNER_OFFSET;
    /// Where an object has what only objects of some kinds have. From there: the kind, a number of 32 bits, and what [`Self::KIND_MAP`] and
    /// [`Self::KIND_SET`] have, the address of their entries.
    pub const OBJECT_STATE: usize = Object::STATE_OFFSET;
    pub const STATE_KIND: usize = Object::KIND_OFFSET;
    pub const KIND_MAP: u32 = crate::ObjectKind::MAP;
    pub const KIND_SET: u32 = crate::ObjectKind::SET;
    pub const STATE_ENTRIES: usize = Self::STATE_KIND + crate::ObjectKind::COLLECTION;
    /// From the address of the entries, for a weak map or set. The others have an empty table there.
    pub const WEAK_LAST: usize = crate::Collection::TABLE + crate::WeakTable::LAST;
    pub const WEAK_FRONT: usize = crate::Collection::TABLE + crate::WeakTable::FRONT;
    pub const WEAK_MASK: usize = crate::Collection::TABLE + crate::WeakTable::MASK;
    pub const WEAK_FACTOR: u64 = crate::WeakTable::FACTOR;
    pub const WEAK_SHIFT: u32 = crate::WeakTable::SHIFT;
    /// The size of an entry, which begins with the key, and where in it the value is.
    pub const WEAK_ENTRY: usize = crate::WeakTable::ENTRY;
    pub const WEAK_VALUE: usize = crate::WeakTable::VALUE;
    pub const ACCESSOR_GET: usize = core::mem::offset_of!(crate::Accessor<'static>, get);
    pub const ACCESSOR_SET: usize = core::mem::offset_of!(crate::Accessor<'static>, set);
    pub const CELL: usize = core::mem::size_of::<ValueCell<'static>>();
    pub const STORE_CELLS: usize = core::mem::size_of::<usize>();
    /// The most cells of a store that is a single piece: its first word says how many, and that of others is higher.
    pub const LEAF_CELLS: usize = crate::Store::LEAF;
    /// The first word of a store with other pieces below it, each of `LEAF_CELLS`: this and how many levels there are.
    pub const STORE_NODE: usize = crate::Store::NODE_MARK;
    pub const ENV_INLINE_SLOTS: usize = Env::INLINE_SLOTS;
    pub const ENV_PARENT: usize = Env::PARENT_OFFSET;
    pub const ENV_TAG: usize = Env::SLOTS_OFFSET;
    pub const ENV_INLINE_TAG: u8 = 0;
    pub const ENV_INLINE_CELLS: usize = Env::SLOTS_OFFSET + 16;
    pub const ENV_BOXED_PTR: usize = Env::SLOTS_OFFSET + 8;
    pub const FAST_CLOSURE_TAG: u8 = 0;
    pub const FAST_CLOSURE: usize = 8;
    pub const FAST_NATIVE_TAG: u8 = Object::FAST_NATIVE_TAG;
    /// Of a bound function without arguments of its own: the function that it calls and the `this` it gives that are at these places.
    pub const FAST_BOUND_TAG: u8 = Object::FAST_BOUND_TAG;
    pub const FAST_BOUND: [usize; 2] = [8, 16];
    pub const FAST_NATIVE_FN: usize = Object::FAST_NATIVE_FN;
    /// The [`crate::Reads`].
    pub const FAST_NATIVE_READS: usize = Object::FAST_NATIVE_FN - core::mem::offset_of!(crate::Native, f) + core::mem::offset_of!(crate::Native, reads);
    /// The [`crate::QuickFn`], 0 if there is none.
    pub const FAST_NATIVE_QUICK: usize = Object::FAST_NATIVE_FN - core::mem::offset_of!(crate::Native, f) + core::mem::offset_of!(crate::Native, quick);
    /// Which of [`crate::Asks`] it is.
    pub const FAST_NATIVE_ASKS: usize = Object::FAST_NATIVE_FN - core::mem::offset_of!(crate::Native, f) + core::mem::offset_of!(crate::Native, asks);
    pub const CLOSURE_FUNC: usize = core::mem::offset_of!(Closure<'static>, func);
    pub const CLOSURE_ENV: usize = core::mem::offset_of!(Closure<'static>, env);
    /// The [`crate::Code`]'s number, 0 without one.
    pub const CLOSURE_CODE: usize = core::mem::offset_of!(Closure<'static>, code);
    pub const STR_UNITS: usize = crate::JsStr::UNITS_OFFSET;
    /// How many bytes a string has: as many as units if each is a character of ASCII.
    pub const STR_LEN: usize = crate::JsStr::LEN_OFFSET;
    /// The string that this one is a part of, from the byte that [`Self::STR_START`] says, or 0.
    pub const STR_WHOLE: usize = crate::JsStr::WHOLE_OFFSET;
    pub const STR_START: usize = crate::JsStr::START_OFFSET;
    /// Where the bytes are, if it is no part.
    pub const STR_BYTES: usize = core::mem::size_of::<crate::JsStr<'static>>();
    /// For how many bytes a string that is no part has room, without the bits that [`Self::STR_ROOM`] leaves out. If not all is ASCII, the units come
    /// after that, from the next even place on. A part of such a string begins where that does.
    pub const STR_CAPACITY: usize = crate::JsStr::CAPACITY_OFFSET;
    pub const STR_ROOM: u32 = !crate::JsStr::LONE;
}

const _: () = assert!(Layout::CELL == if cfg!(feature = "whole") { 8 } else { 16 });
const _: () = assert!(Layout::STR_UNITS == crate::JsStr::UNITS_OFFSET);
const _: () = assert!(Layout::STR_UNITS == 12);
const _: () = assert!(core::mem::size_of::<crate::JsString<'static>>() == 8);
const _: () = assert!(Object::CLASS_OFFSET == Object::SPARSE_OFFSET + 4);
#[cfg(not(feature = "whole"))]
const _: () = assert!(Layout::ARRAY_LEN == 152 && Layout::ARRAY_ROOT == 136);
const _: () = assert!(Layout::NODE_TAIL_META == 8 + 128 * Layout::CELL);
const _: () = assert!(core::mem::size_of::<crate::KeptString>() == 8);
