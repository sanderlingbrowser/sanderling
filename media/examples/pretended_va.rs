//! A `libva.so.2` for tests, as computers that build this have no graphics card. It takes whatever
//! FFmpeg wants to have decoded and paints every picture in the same colour, which no film for tests
//! has. So it shows whether pictures come from here, in the right order and format, and what
//! happens when a card fails. It does not show whether a real one likes what it gets.
//!
//! The variable `PRETENDED_VA` says what is wrong with it: `deep` has only surfaces with 10 bits,
//! `refuses` cannot decode after all, `blind` gives no picture back, and a number is how many
//! pictures it decodes before it fails.

#![cfg(target_os = "linux")]
// Only FFmpeg calls these, in the way that libva documents.
#![expect(clippy::missing_safety_doc)]

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::sync::{LazyLock, Mutex};
use std::{env, ptr};

type Display = *mut c_void;

const FAILED: c_int = 1;
const NOT_DONE: c_int = 0x14;
/// H.264, VP8, VP9, AV1 and HEVC, as in `VAProfile`.
const PROFILES: [c_int; 7] = [13, 6, 7, 14, 19, 32, 17];
const MOST: u32 = 4096;
/// Brightness, blue and red.
const PAINT: [u8; 3] = [150, 40, 210];

/// `VAImageFormat`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ImageFormat {
    fourcc: u32,
    byte_order: u32,
    bits: u32,
    others: [u32; 9],
}

/// `VAImage`
#[repr(C)]
pub struct Image {
    id: u32,
    format: ImageFormat,
    buffer: u32,
    width: u16,
    height: u16,
    size: u32,
    planes: u32,
    pitches: [u32; 3],
    offsets: [u32; 3],
    others: [u32; 7],
}

/// `VASurfaceAttrib`
#[repr(C)]
pub struct SurfaceAttribute {
    kind: c_int,
    flags: u32,
    value_kind: c_int,
    value: i64,
}

/// `VAConfigAttrib`
#[repr(C)]
pub struct Attribute {
    kind: c_int,
    value: c_uint,
}

#[derive(Default)]
struct State {
    last: u32,
    decoded: u32,
    /// Whether each surface has been decoded to.
    surfaces: HashMap<u32, bool>,
    current: u32,
    images: HashMap<u32, (usize, Vec<u8>)>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);
static FAULT: LazyLock<String> = LazyLock::new(|| env::var("PRETENDED_VA").unwrap_or_default());

fn new_id(state: &mut State) -> u32 {
    state.last += 1;
    state.last
}

fn format() -> ImageFormat {
    let (name, bits) = if *FAULT == "deep" { (b"P010", 24) } else { (b"NV12", 12) };
    ImageFormat { fourcc: u32::from_le_bytes(*name), byte_order: 1, bits, ..Default::default() }
}

macro_rules! do_nothing {
    ($($name:ident -> $result:expr;)*) => {
        $(#[unsafe(no_mangle)]
        pub extern "C" fn $name() -> c_int { $result })*
    };
}

do_nothing! {
    vaTerminate -> 0;
    vaDisplayIsValid -> 1;
    vaSetDriverName -> 0;
    vaDestroyConfig -> 0;
    vaDestroyContext -> 0;
    vaDestroyBuffer -> 0;
    vaRenderPicture -> 0;
    vaSyncSurface -> 0;
    vaSyncBuffer -> 0;
    vaUnmapBuffer -> 0;
    vaMaxNumProfiles -> PROFILES.len() as c_int;
    vaMaxNumEntrypoints -> 4;
    vaMaxNumImageFormats -> 4;
    vaDeriveImage -> NOT_DONE;
    vaPutImage -> NOT_DONE;
    vaAcquireBufferHandle -> NOT_DONE;
    vaReleaseBufferHandle -> NOT_DONE;
    vaExportSurfaceHandle -> NOT_DONE;
    vaGetDisplayAttributes -> NOT_DONE;
}

macro_rules! give_nothing {
    ($($name:ident)*) => {
        $(#[unsafe(no_mangle)]
        pub extern "C" fn $name() -> *const c_char { ptr::null() })*
    };
}

// The first is that of X11.
give_nothing! { vaGetDisplay vaSetErrorCallback vaSetInfoCallback }

#[unsafe(no_mangle)]
pub extern "C" fn vaGetDisplayDRM(_: c_int) -> Display {
    ptr::without_provenance_mut(64)
}

#[unsafe(no_mangle)]
pub extern "C" fn vaErrorStr(_: c_int) -> *const c_char {
    c"pretended".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn vaProfileStr(_: c_int) -> *const c_char {
    c"pretended".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn vaEntrypointStr(_: c_int) -> *const c_char {
    c"pretended".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn vaQueryVendorString(_: Display) -> *const c_char {
    c"pretended".as_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaInitialize(_: Display, major: *mut c_int, minor: *mut c_int) -> c_int {
    unsafe {
        *major = 1;
        *minor = 20;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaQueryConfigProfiles(
    _: Display,
    list: *mut c_int,
    count: *mut c_int,
) -> c_int {
    unsafe {
        ptr::copy_nonoverlapping(PROFILES.as_ptr(), list, PROFILES.len());
        *count = PROFILES.len() as c_int;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaQueryConfigEntrypoints(
    _: Display,
    _: c_int,
    list: *mut c_int,
    count: *mut c_int,
) -> c_int {
    unsafe {
        *list = 1;
        *count = 1;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaGetConfigAttributes(
    _: Display,
    _: c_int,
    _: c_int,
    list: *mut Attribute,
    count: c_int,
) -> c_int {
    for attribute in unsafe { std::slice::from_raw_parts_mut(list, count as usize) } {
        attribute.value = match attribute.kind {
            // Colours at half the size, with 8 and 10 bits.
            0 => 0x101,
            18 | 19 => MOST,
            _ => 0x8000_0000,
        };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaQueryImageFormats(
    _: Display,
    list: *mut ImageFormat,
    count: *mut c_int,
) -> c_int {
    unsafe {
        *list = format();
        *count = 1;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaCreateConfig(
    _: Display,
    _: c_int,
    _: c_int,
    _: *mut c_void,
    _: c_int,
    id: *mut u32,
) -> c_int {
    if *FAULT == "refuses" {
        return FAILED;
    }
    unsafe { *id = 1 };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaQuerySurfaceAttributes(
    _: Display,
    _: u32,
    list: *mut SurfaceAttribute,
    count: *mut c_uint,
) -> c_int {
    let values = [(1, format().fourcc), (2, 16), (3, MOST), (4, 16), (5, MOST)];
    unsafe {
        if !list.is_null() {
            for (at, (kind, value)) in values.into_iter().enumerate() {
                let value = i64::from(value);
                list.add(at).write(SurfaceAttribute { kind, flags: 3, value_kind: 1, value });
            }
        }
        *count = values.len() as c_uint;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaCreateSurfaces(
    _: Display,
    _: c_uint,
    _: c_uint,
    _: c_uint,
    list: *mut u32,
    count: c_uint,
    _: *mut SurfaceAttribute,
    _: c_uint,
) -> c_int {
    let mut state = STATE.lock().unwrap();
    for at in 0..count as usize {
        let id = new_id(&mut state);
        state.surfaces.insert(id, false);
        unsafe { *list.add(at) = id };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaDestroySurfaces(_: Display, list: *mut u32, count: c_int) -> c_int {
    let mut state = STATE.lock().unwrap();
    for at in 0..count as usize {
        state.surfaces.remove(&unsafe { *list.add(at) });
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaCreateContext(
    _: Display,
    _: u32,
    _: c_int,
    _: c_int,
    _: c_int,
    _: *mut u32,
    _: c_int,
    id: *mut u32,
) -> c_int {
    unsafe { *id = 1 };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaCreateBuffer(
    _: Display,
    _: u32,
    _: c_int,
    _: c_uint,
    _: c_uint,
    _: *mut c_void,
    id: *mut u32,
) -> c_int {
    unsafe { *id = 1 };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn vaBeginPicture(_: Display, _: u32, surface: u32) -> c_int {
    STATE.lock().unwrap().current = surface;
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn vaEndPicture(_: Display, _: u32) -> c_int {
    let mut state = STATE.lock().unwrap();
    if FAULT.parse().is_ok_and(|most: u32| state.decoded >= most) {
        return FAILED;
    }
    state.decoded += 1;
    let current = state.current;
    state.surfaces.insert(current, true);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaCreateImage(
    _: Display,
    format: *mut ImageFormat,
    width: c_int,
    height: c_int,
    image: *mut Image,
) -> c_int {
    let deep = 1 + u32::from(*FAULT == "deep");
    // Lines are longer than the picture is wide, as with real ones.
    let pitch = (width as u32 * deep).next_multiple_of(256) + 256;
    let size = pitch * height as u32 * 3 / 2;
    let mut state = STATE.lock().unwrap();
    let id = new_id(&mut state);
    let lines = pitch as usize * height as usize;
    state.images.insert(id, (lines, vec![0; size as usize]));
    unsafe {
        image.write(Image {
            id,
            format: *format,
            buffer: id,
            width: width as u16,
            height: height as u16,
            size,
            planes: 2,
            pitches: [pitch, pitch, 0],
            offsets: [0, lines as u32, 0],
            others: [0; 7],
        });
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn vaDestroyImage(_: Display, image: u32) -> c_int {
    STATE.lock().unwrap().images.remove(&image);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn vaGetImage(
    _: Display,
    surface: u32,
    _: c_int,
    _: c_int,
    _: c_uint,
    _: c_uint,
    image: u32,
) -> c_int {
    let mut state = STATE.lock().unwrap();
    if *FAULT == "blind" || !state.surfaces[&surface] {
        return FAILED;
    }
    let (lines, data) = state.images.get_mut(&image).unwrap();
    let (bright, colors) = data.split_at_mut(*lines);
    if *FAULT == "deep" {
        // A bit less than the next value, which it has to be rounded to.
        let deep = |value: u8| ((u16::from(value) << 8) - 0x40).to_le_bytes();
        bright.as_chunks_mut().0.fill(deep(PAINT[0]));
        for pair in colors.as_chunks_mut::<4>().0 {
            (pair[..2]).copy_from_slice(&deep(PAINT[1]));
            (pair[2..]).copy_from_slice(&deep(PAINT[2]));
        }
    } else {
        bright.fill(PAINT[0]);
        colors.as_chunks_mut().0.fill([PAINT[1], PAINT[2]]);
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vaMapBuffer(_: Display, buffer: u32, start: *mut *mut c_void) -> c_int {
    let mut state = STATE.lock().unwrap();
    let Some((_, data)) = state.images.get_mut(&buffer) else {
        return FAILED;
    };
    unsafe { *start = data.as_mut_ptr().cast() };
    0
}
