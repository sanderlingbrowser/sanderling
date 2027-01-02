//! Pictures from PipeWire, which is how desktops hand out screens under Wayland.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use super::library;
use crate::mode::LARGEST;
use crate::picture::bgra;
use crate::unpack::shrink;
use crate::{Layout, OnPicture, Picture, Problem, Wish, failed, now};

type Object = *mut c_void;

library::functions! {
    pw_init(*mut c_int, *mut c_void);
    pw_thread_loop_new(*const c_char, *const c_void) -> Object;
    pw_thread_loop_get_loop(Object) -> Object;
    pw_thread_loop_start(Object) -> c_int;
    pw_thread_loop_stop(Object);
    pw_thread_loop_destroy(Object);
    pw_context_new(Object, Object, usize) -> Object;
    pw_context_connect_fd(Object, c_int, Object, usize) -> Object;
    pw_context_destroy(Object);
    pw_core_disconnect(Object) -> c_int;
    pw_properties_new_string(*const c_char) -> Object;
    pw_stream_new(Object, *const c_char, Object) -> Object;
    pw_stream_add_listener(Object, *mut Hook, *const Events, Object);
    pw_stream_connect(Object, c_int, u32, c_int, *const *const u64, u32) -> c_int;
    pw_stream_update_params(Object, *const *const u64, u32) -> c_int;
    pw_stream_dequeue_buffer(Object) -> *mut Given;
    pw_stream_queue_buffer(Object, *mut Given) -> c_int;
    pw_stream_destroy(Object);
}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        // SAFETY: the library does nothing when it is loaded, and its interface is fixed.
        .get_or_init(|| unsafe {
            let functions = Functions::find(&[library::open(&["libpipewire-0.3.so.0"])?])?;
            (functions.pw_init)(null_mut(), null_mut());
            Some(functions)
        })
        .as_ref()
}

/// A place in the library's lists of whom to call.
#[repr(C)]
struct Hook([usize; 6]);

#[repr(C)]
struct Events {
    version: u32,
    destroy: Option<unsafe extern "C" fn(Object)>,
    state: Option<unsafe extern "C" fn(Object, c_int, c_int, *const c_char)>,
    control: Option<unsafe extern "C" fn()>,
    io: Option<unsafe extern "C" fn()>,
    param: Option<unsafe extern "C" fn(Object, u32, *const u32)>,
    add_buffer: Option<unsafe extern "C" fn()>,
    remove_buffer: Option<unsafe extern "C" fn()>,
    process: Option<unsafe extern "C" fn(Object)>,
    /// Only called for other kinds of streams, and unknown to older versions.
    others: [usize; 3],
}

static EVENTS: Events = Events {
    version: 0,
    destroy: None,
    state: Some(hear_state),
    control: None,
    io: None,
    param: Some(hear_param),
    add_buffer: None,
    remove_buffer: None,
    process: Some(hear_picture),
    others: [0; 3],
};

/// What a buffer is given out in.
#[repr(C)]
struct Given {
    buffer: *mut Buffer,
    // The rest is not used.
}

#[repr(C)]
struct Buffer {
    note_count: u32,
    data_count: u32,
    notes: *const Note,
    datas: *const Data,
}

#[repr(C)]
struct Note {
    kind: u32,
    size: u32,
    data: *const c_void,
}

#[repr(C)]
struct Data {
    kind: u32,
    flags: u32,
    file: i64,
    offset: u32,
    most: u32,
    data: *const u8,
    chunk: *const Chunk,
}

#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Region {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

const NOTE_CROP: u32 = 2;
const CHUNK_BROKEN: i32 = 1;

/// The numbers of formats: with red first or blue first, and with or without a last byte.
const RED_FIRST: [u32; 2] = [7, 11];
const BLUE_FIRST: [u32; 2] = [8, 12];

const STATE_ERROR: c_int = -1;
const STATE_UNCONNECTED: c_int = 0;
const STATE_CONNECTING: c_int = 1;

/// Writes values in PipeWire's own format: their size in bytes, their kind and themselves, each at
/// a multiple of 8.
mod values {
    pub const ID: u32 = 3;
    pub const INT: u32 = 4;
    pub const RECTANGLE: u32 = 10;
    pub const FRACTION: u32 = 11;
    pub const OBJECT: u32 = 15;
    pub const CHOICE: u32 = 19;

    pub const RANGE: u32 = 1;
    pub const ENUM: u32 = 3;
    pub const FLAGS: u32 = 4;

    pub const PARAM_FORMATS: u32 = 3;
    pub const PARAM_FORMAT: u32 = 4;
    pub const PARAM_BUFFERS: u32 = 5;
    pub const PARAM_NOTES: u32 = 6;
    pub const FORMAT: u32 = 0x40003;
    pub const BUFFERS: u32 = 0x40004;
    pub const NOTES: u32 = 0x40005;

    pub const MEDIA: u32 = 1;
    pub const SUBTYPE: u32 = 2;
    pub const PIXELS: u32 = 0x20001;
    pub const SIZE: u32 = 0x20003;
    pub const RATE: u32 = 0x20004;
    pub const MOST_RATE: u32 = 0x20005;

    pub struct Property {
        pub key: u32,
        pub words: Vec<u32>,
    }

    fn padded(mut words: Vec<u32>) -> Vec<u32> {
        words.resize(words.len().next_multiple_of(2), 0);
        words
    }

    pub fn one(key: u32, kind: u32, value: &[u32]) -> Property {
        let words = [&[value.len() as u32 * 4, kind], value].concat();
        Property { key, words }
    }

    /// The first value is what would be best.
    pub fn choice(key: u32, choice: u32, kind: u32, values: &[&[u32]]) -> Property {
        let each = values.first().map_or(0, |value| value.len()) as u32 * 4;
        let body = [&[choice, 0, each, kind][..], &values.concat()].concat();
        one(key, CHOICE, &body)
    }

    /// As numbers of 64 bits, so that it lies at a multiple of 8.
    pub fn object(kind: u32, id: u32, properties: Vec<Property>) -> Vec<u64> {
        let mut words = vec![0, OBJECT, kind, id];
        for property in properties {
            words.extend([property.key, 0]);
            words.extend(padded(property.words));
        }
        words[0] = words.len() as u32 * 4 - 8;
        let double = |two: &[u32]| {
            let [a, b, c, d] = two[0].to_ne_bytes();
            let [e, f, g, h] = two[1].to_ne_bytes();
            u64::from_ne_bytes([a, b, c, d, e, f, g, h])
        };
        words.chunks_exact(2).map(double).collect()
    }

    /// The values of an object by their keys. A choice that is made has one value left, which
    /// comes in its place.
    pub fn read(words: &[u32]) -> Option<Vec<(u32, u32, &[u32])>> {
        let [size, OBJECT, _, _, rest @ ..] = words else {
            return None;
        };
        let mut rest = rest.get(..(*size as usize / 4).checked_sub(2)?)?;
        let mut found = Vec::new();
        while let [key, _, size, kind, after @ ..] = rest {
            let length = (*size as usize).div_ceil(4);
            let mut value = after.get(..length)?;
            let mut kind = *kind;
            if kind == CHOICE
                && let [_, _, size, of, first @ ..] = value
            {
                kind = *of;
                value = first.get(..(*size as usize).div_ceil(4))?;
            }
            found.push((*key, kind, value));
            rest = after.get(length.next_multiple_of(2)..).unwrap_or_default();
        }
        Some(found)
    }
}

/// What the stream's thread uses. Others only touch it under the lock.
struct Heard {
    functions: &'static Functions,
    stream: Object,
    wish: Wish,
    /// Once both sides have agreed: size, and whether red comes first.
    format: Option<(u32, u32, bool)>,
    on_picture: OnPicture,
    on_end: Option<Box<dyn FnOnce() + Send>>,
}

pub struct Stream {
    functions: &'static Functions,
    main: Object,
    context: Object,
    core: Object,
    /// Both have an address that the library keeps.
    heard: Box<Heard>,
    _hook: Box<Hook>,
}

// SAFETY: the library allows any thread to use them under the lock.
unsafe impl Send for Stream {}

impl Stream {
    pub fn open(
        remote: OwnedFd,
        node: u32,
        wish: Wish,
        on_picture: OnPicture,
        on_end: Box<dyn FnOnce() + Send>,
    ) -> Result<Self, Problem> {
        let functions = functions().ok_or_else(|| failed("PipeWire's library is missing"))?;
        let mut new = Self {
            functions,
            main: null_mut(),
            context: null_mut(),
            core: null_mut(),
            heard: Box::new(Heard {
                functions,
                stream: null_mut(),
                wish,
                format: None,
                on_picture,
                on_end: Some(on_end),
            }),
            _hook: Box::new(Hook([0; 6])),
        };
        let formats = formats(wish);
        let check = |object: Object| {
            let is_there = !object.is_null();
            is_there
                .then_some(object)
                .ok_or_else(|| failed("PipeWire does not work"))
        };
        // SAFETY: what is made is checked, and `drop` frees it. The library takes the file and
        // the properties. Its thread runs only after `start`, when all is set up.
        unsafe {
            new.main = check((functions.pw_thread_loop_new)(c"Screen".as_ptr(), null()))?;
            let inner = (functions.pw_thread_loop_get_loop)(new.main);
            new.context = check((functions.pw_context_new)(inner, null_mut(), 0))?;
            let file = remote.into_raw_fd();
            new.core = check((functions.pw_context_connect_fd)(
                new.context,
                file,
                null_mut(),
                0,
            ))?;
            let about = c"media.type=Video media.category=Capture media.role=Screen";
            let about = (functions.pw_properties_new_string)(about.as_ptr());
            let stream = (functions.pw_stream_new)(new.core, c"Sanderling".as_ptr(), about);
            new.heard.stream = check(stream)?;
            let data = (&raw mut *new.heard).cast();
            (functions.pw_stream_add_listener)(stream, &mut *new._hook, &EVENTS, data);
            // It receives, connects by itself, and wants to have the memory mapped.
            let params = [formats.as_ptr()];
            if (functions.pw_stream_connect)(stream, 0, node, 1 | 4, params.as_ptr(), 1) < 0
                || (functions.pw_thread_loop_start)(new.main) < 0
            {
                return Err(failed("PipeWire does not give the stream"));
            }
        }
        Ok(new)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let functions = self.functions;
        // SAFETY: once the thread has stopped, nobody else uses them. Each is only there if those
        // before it are.
        unsafe {
            if self.main.is_null() {
                return;
            }
            (functions.pw_thread_loop_stop)(self.main);
            // Destroying the stream tells of its last state, which is no news.
            self.heard.on_end = None;
            if !self.heard.stream.is_null() {
                (functions.pw_stream_destroy)(self.heard.stream);
            }
            if !self.core.is_null() {
                (functions.pw_core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (functions.pw_context_destroy)(self.context);
            }
            (functions.pw_thread_loop_destroy)(self.main);
        }
    }
}

/// Everything that we can read. We say nothing of memory on the graphics card, so the desktop
/// copies pictures into ordinary memory.
fn formats(wish: Wish) -> Vec<u64> {
    use values::*;
    let [bgrx, bgra] = BLUE_FIRST;
    let [rgbx, rgba] = RED_FIRST;
    let rate = (wish.frame_rate * 1000.0).round() as u32;
    object(
        FORMAT,
        PARAM_FORMATS,
        vec![
            one(MEDIA, ID, &[2]),
            one(SUBTYPE, ID, &[1]),
            choice(
                PIXELS,
                ENUM,
                ID,
                &[&[bgrx], &[bgrx], &[bgra], &[rgbx], &[rgba]],
            ),
            choice(
                SIZE,
                RANGE,
                RECTANGLE,
                &[&[1920, 1080], &[1, 1], &[LARGEST, LARGEST]],
            ),
            // Zero: pictures come when something changes, but not more often than below.
            choice(RATE, RANGE, FRACTION, &[&[0, 1], &[0, 1], &[240, 1]]),
            choice(
                MOST_RATE,
                RANGE,
                FRACTION,
                &[&[rate, 1000], &[1, 10], &[rate.max(1000), 1000]],
            ),
        ],
    )
}

unsafe extern "C" fn hear_state(heard: Object, old: c_int, new: c_int, why: *const c_char) {
    // SAFETY: the address is that of `Stream::heard`, which only this thread uses. The text is
    // null or a string.
    unsafe {
        let heard = &mut *heard.cast::<Heard>();
        if !why.is_null() {
            log::warn!("screen: {}", CStr::from_ptr(why).to_string_lossy());
        }
        let is_lost = new == STATE_UNCONNECTED && old >= STATE_CONNECTING;
        if (new == STATE_ERROR || is_lost)
            && let Some(on_end) = heard.on_end.take()
        {
            on_end();
        }
    }
}

unsafe extern "C" fn hear_param(heard: Object, id: u32, param: *const u32) {
    if id != values::PARAM_FORMAT || param.is_null() {
        return;
    }
    // SAFETY: as above. The value begins with its size, and is there for as long as this runs.
    unsafe {
        let heard = &mut *heard.cast::<Heard>();
        let length = (*param as usize).min(1 << 16) / 4 + 2;
        let Some((width, height, is_red_first)) = agreed(std::slice::from_raw_parts(param, length))
        else {
            return;
        };
        heard.format = Some((width, height, is_red_first));
        use values::*;
        // Ordinary memory of either kind, and which part of it the window fills.
        let kinds = 1 << 1 | 1 << 2;
        let buffers = object(
            BUFFERS,
            PARAM_BUFFERS,
            vec![choice(6, FLAGS, INT, &[&[kinds]])],
        );
        let size = size_of::<Region>() as u32;
        let notes = vec![one(1, ID, &[NOTE_CROP]), one(2, INT, &[size])];
        let notes = object(NOTES, PARAM_NOTES, notes);
        let params = [buffers.as_ptr(), notes.as_ptr()];
        (heard.functions.pw_stream_update_params)(heard.stream, params.as_ptr(), 2);
    }
}

/// The size, and whether red comes first.
fn agreed(words: &[u32]) -> Option<(u32, u32, bool)> {
    let values = values::read(words)?;
    let find = |key, kind| {
        let mut values = values.iter();
        Some(values.find(|value| (value.0, value.1) == (key, kind))?.2)
    };
    let pixels = *find(values::PIXELS, values::ID)?.first()?;
    let [width, height] = *find(values::SIZE, values::RECTANGLE)? else {
        return None;
    };
    let is_red_first = RED_FIRST.contains(&pixels);
    let is_known = is_red_first || BLUE_FIRST.contains(&pixels);
    let sizes = 1..=LARGEST;
    (is_known && sizes.contains(&width) && sizes.contains(&height)).then_some((
        width,
        height,
        is_red_first,
    ))
}

unsafe extern "C" fn hear_picture(heard: Object) {
    // SAFETY: as above. A buffer is ours until it is given back.
    unsafe {
        let heard = &mut *heard.cast::<Heard>();
        let functions = heard.functions;
        let mut newest: *mut Given = null_mut();
        loop {
            let next = (functions.pw_stream_dequeue_buffer)(heard.stream);
            if next.is_null() {
                break;
            }
            if !newest.is_null() {
                (functions.pw_stream_queue_buffer)(heard.stream, newest);
            }
            newest = next;
        }
        if newest.is_null() {
            return;
        }
        let picture = heard.read(&*(*newest).buffer);
        (functions.pw_stream_queue_buffer)(heard.stream, newest);
        if let Some(picture) = picture {
            (heard.on_picture)(picture);
        }
    }
}

impl Heard {
    /// Safety: the buffer must be one of the library's that is ours.
    unsafe fn read(&self, buffer: &Buffer) -> Option<Picture> {
        let (width, height, is_red_first) = self.format?;
        let time = now();
        // SAFETY: the library fills these in, and a buffer has at least one part.
        let (data, chunk, notes) = unsafe {
            if buffer.data_count == 0 {
                return None;
            }
            let data = &*buffer.datas;
            let notes = match buffer.note_count {
                0 => &[][..],
                count => std::slice::from_raw_parts(buffer.notes, count as usize),
            };
            (data, data.chunk.as_ref()?, notes)
        };
        if data.data.is_null() || chunk.flags & CHUNK_BROKEN != 0 || chunk.size == 0 {
            return None;
        }
        // The other program can write anything there, also while this reads, so everything is
        // looked at once and checked.
        let stride = usize::try_from(chunk.stride).ok()?;
        let start = chunk.offset.min(data.most) as usize;
        let size = (chunk.size as usize).min(data.most as usize - start);
        // SAFETY: the library has mapped `most` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(data.data.add(start), size) };

        let crop = notes.iter().find(|note| {
            note.kind == NOTE_CROP
                && note.size as usize >= size_of::<Region>()
                && !note.data.is_null()
        });
        // SAFETY: there are as many bytes as was checked.
        let crop = crop.map(|note| unsafe { note.data.cast::<Region>().read_unaligned() });
        let (x, y, width, height) = part(crop, width, height)?;
        let start = (y as usize).checked_mul(stride)? + x as usize * 4;
        let data = bgra(bytes.get(start..)?, stride, width, height, is_red_first)?;
        let to = self.wish.fit(width, height);
        Some(Picture {
            width: to.0,
            height: to.1,
            layout: Layout::Bgra,
            data: shrink(data, (width, height), to),
            time,
        })
    }
}

/// The part of the picture that a window fills: left, top, width and height.
fn part(crop: Option<Region>, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let Some(crop) = crop.filter(|crop| crop.width > 0 && crop.height > 0) else {
        return Some((0, 0, width, height));
    };
    let (x, y) = (u32::try_from(crop.x).ok()?, u32::try_from(crop.y).ok()?);
    let across = crop.width.min(width.checked_sub(x)?);
    let down = crop.height.min(height.checked_sub(y)?);
    (across > 0 && down > 0).then_some((x, y, across, down))
}

#[cfg(test)]
mod tests {
    use super::values::*;
    use super::*;

    fn words(object: &[u64]) -> Vec<u32> {
        let words = object.iter().flat_map(|two| {
            let [a, b, c, d, e, f, g, h] = two.to_ne_bytes();
            [[a, b, c, d], [e, f, g, h]]
        });
        words.map(u32::from_ne_bytes).collect()
    }

    /// Laid out as PipeWire's own `spa_pod_builder` does it.
    #[test]
    fn layout() {
        let made = object(
            NOTES,
            PARAM_NOTES,
            vec![one(1, ID, &[2]), one(2, INT, &[16])],
        );
        let wanted = [56, 15, 0x40005, 6, 1, 0, 4, 3, 2, 0, 2, 0, 4, 4, 16, 0];
        assert_eq!(words(&made), wanted);
        let made = object(
            FORMAT,
            3,
            vec![choice(PIXELS, ENUM, ID, &[&[8], &[8], &[7]])],
        );
        let wanted = [
            52, 15, 0x40003, 3, PIXELS, 0, 28, 19, 3, 0, 4, 3, 8, 8, 7, 0,
        ];
        assert_eq!(words(&made)[1..], wanted[1..]);
        // With what fills the last value up, as the library writes it.
        assert_eq!(words(&made)[0], 56);
    }

    #[test]
    fn agreement() {
        let format = |pixels: u32, size: &[u32]| {
            let size = one(SIZE, RECTANGLE, size);
            let pixels = choice(PIXELS, 0, ID, &[&[pixels]]);
            words(&object(
                FORMAT,
                PARAM_FORMAT,
                vec![one(MEDIA, ID, &[2]), pixels, size],
            ))
        };
        assert_eq!(agreed(&format(8, &[640, 480])), Some((640, 480, false)));
        assert_eq!(agreed(&format(11, &[1, 2])), Some((1, 2, true)));
        assert_eq!(agreed(&format(15, &[640, 480])), None);
        assert_eq!(agreed(&format(8, &[0, 480])), None);
        assert_eq!(agreed(&format(8, &[640, 1 << 20])), None);
        assert_eq!(agreed(&format(8, &[640])), None);
        let whole = format(8, &[640, 480]);
        for end in 0..whole.len() {
            assert_eq!(agreed(&whole[..end]), None);
            let mut broken = whole.clone();
            broken[end] = u32::MAX;
            let _ = agreed(&broken);
        }
    }

    #[test]
    fn crops() {
        let crop = |x, y, width, height| {
            Some(Region {
                x,
                y,
                width,
                height,
            })
        };
        assert_eq!(part(None, 10, 8), Some((0, 0, 10, 8)));
        assert_eq!(part(crop(0, 0, 0, 0), 10, 8), Some((0, 0, 10, 8)));
        assert_eq!(part(crop(2, 3, 4, 4), 10, 8), Some((2, 3, 4, 4)));
        assert_eq!(part(crop(2, 3, 100, u32::MAX), 10, 8), Some((2, 3, 8, 5)));
        assert_eq!(part(crop(-1, 0, 4, 4), 10, 8), None);
        assert_eq!(part(crop(10, 0, 4, 4), 10, 8), None);
    }
}
