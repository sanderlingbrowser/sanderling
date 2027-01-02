//! Encodes H.264 with the FFmpeg that Linux has installed, if that comes with an encoder. Nothing
//! of it comes with Sanderling.
//!
//! Only on the processor: FFmpeg's encoders for graphics cards want pictures that are already
//! there, and that takes parts of its structures that change with each version.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use bytes::Bytes;

use super::{Coder, EncodedPicture};
use crate::decode::{Failed, avc, live};
use crate::format::Micros;
use crate::library;

type Object = *mut c_void;

#[repr(C)]
struct Packet {
    buffer: Object,
    pts: i64,
    dts: i64,
    data: *const u8,
    size: c_int,
    stream: c_int,
    flags: c_int,
}

#[repr(C)]
struct Frame {
    data: [*mut u8; 8],
    line: [c_int; 8],
    extended: *const *const u8,
    width: c_int,
    height: c_int,
    samples: c_int,
    format: c_int,
    /// Whether it is a key frame, and its type. Since version 8 only the type, and a gap at the
    /// end instead.
    key_or_type: [c_int; 2],
    aspect: [c_int; 2],
    pts: i64,
}

#[repr(C)]
struct CodecInfo {
    name: *const c_char,
    long_name: *const c_char,
    kind: c_int,
    id: c_int,
}

/// The start of `AVCodecParameters` up to version 6.
#[repr(C)]
struct Parameters {
    kind: c_int,
    id: c_int,
    tag: u32,
    extra: *mut u8,
    extra_size: c_int,
    format: c_int,
    rest: Shape,
}

/// What follows in all versions.
#[repr(C)]
#[derive(Clone, Copy)]
struct Shape {
    bitrate: i64,
    sample_bits: [c_int; 2],
    profile: c_int,
    level: c_int,
    width: c_int,
    height: c_int,
}

/// Since version 7 there is something in between.
#[repr(C)]
struct NewParameters {
    start: [c_int; 3],
    extra: *mut u8,
    extra_size: c_int,
    side: Object,
    side_count: c_int,
    format: c_int,
    rest: Shape,
}

library::functions! {
    avcodec_find_encoder_by_name(*const c_char) -> *const CodecInfo;
    avcodec_alloc_context3(*const CodecInfo) -> Object;
    avcodec_free_context(*mut Object);
    avcodec_parameters_alloc() -> *mut Parameters;
    avcodec_parameters_free(*mut *mut Parameters);
    avcodec_parameters_to_context(Object, *const Parameters) -> c_int;
    avcodec_open2(Object, *const CodecInfo, *mut Object) -> c_int;
    avcodec_send_frame(Object, *const Frame) -> c_int;
    avcodec_receive_packet(Object, *mut Packet) -> c_int;
    av_packet_alloc() -> *mut Packet;
    av_packet_free(*mut *mut Packet);
    av_packet_unref(*mut Packet);
    av_frame_alloc() -> *mut Frame;
    av_frame_free(*mut *mut Frame);
    av_frame_get_buffer(*mut Frame, c_int) -> c_int;
    av_frame_make_writable(*mut Frame) -> c_int;
    av_opt_set(Object, *const c_char, *const c_char, c_int) -> c_int;
    av_opt_set_int(Object, *const c_char, i64, c_int) -> c_int;
    av_log_set_level(c_int);
}

/// With the version of libavcodec.
fn functions() -> Option<&'static (Functions, u32)> {
    static FUNCTIONS: OnceLock<Option<(Functions, u32)>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| {
            (58..=63).rev().find_map(|version| {
                // SAFETY: FFmpeg's libraries do nothing when they are loaded, and the functions
                // have these types in all of these versions. The last one only sets a number.
                unsafe {
                    let codec = library::open(&[&format!("libavcodec.so.{version}")])?;
                    let util = library::open(&[&format!("libavutil.so.{}", version - 2)])?;
                    let functions = Functions::find(&[codec, util])?;
                    (functions.av_log_set_level)(8);
                    Some((functions, version))
                }
            })
        })
        .as_ref()
}

/// The better one first.
const NAMES: [&CStr; 2] = [c"libx264", c"libopenh264"];

/// Whether a small picture can be encoded, and comes out as the kind that every browser takes.
pub fn supported() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        let mut out = Vec::new();
        h264(64, 48, 100_000, 30, true)
            .and_then(|mut coder| coder.encode(&[128; 64 * 48 * 3 / 2], 0, true, &mut out))
            .is_ok()
            && out.len() == 1
    })
}

pub fn h264(
    width: u32,
    height: u32,
    bitrate: u32,
    frame_rate: u32,
    _by_processor: bool,
) -> Result<Box<dyn Coder>, Failed> {
    let (functions, version) = functions().ok_or_else(|| Failed("no FFmpeg".into()))?;
    let mut error = Failed("FFmpeg has no encoder for H.264".into());
    for name in NAMES {
        // SAFETY: the name ends with a zero.
        let info = unsafe { (functions.avcodec_find_encoder_by_name)(name.as_ptr()) };
        if info.is_null() {
            continue;
        }
        match H264::new(functions, *version, info, name, (width, height), bitrate, frame_rate) {
            Ok(coder) => return Ok(Box::new(coder)),
            Err(failed) => error = failed,
        }
    }
    Err(error)
}

struct H264 {
    functions: &'static Functions,
    version: u32,
    context: Object,
    packet: *mut Packet,
    frame: *mut Frame,
    width: u32,
    height: u32,
    /// The encoder counts pictures, and plans with the rate that it started with.
    started_rate: u32,
    count: i64,
    /// Whether the bit rate can change while it runs.
    flexible: bool,
}

impl H264 {
    fn new(
        functions: &'static Functions,
        version: u32,
        info: *const CodecInfo,
        name: &CStr,
        (width, height): (u32, u32),
        bitrate: u32,
        frame_rate: u32,
    ) -> Result<Self, Failed> {
        // SAFETY: every object is made by FFmpeg, checked, and freed by `drop`. The parameters
        // have the shape of this version.
        unsafe {
            let coder = Self {
                functions,
                version,
                context: (functions.avcodec_alloc_context3)(info),
                packet: (functions.av_packet_alloc)(),
                frame: (functions.av_frame_alloc)(),
                width,
                height,
                started_rate: frame_rate,
                count: 0,
                flexible: name == c"libx264",
            };
            let mut parameters = (functions.avcodec_parameters_alloc)();
            if coder.context.is_null()
                || coder.packet.is_null()
                || coder.frame.is_null()
                || parameters.is_null()
            {
                return Err(Failed("out of memory".into()));
            }
            (*parameters).kind = (*info).kind;
            (*parameters).id = (*info).id;
            // The format is that of three planes.
            let shape = if version >= 61 {
                let parameters = parameters.cast::<NewParameters>();
                (*parameters).format = 0;
                &raw mut (*parameters).rest
            } else {
                (*parameters).format = 0;
                &raw mut (*parameters).rest
            };
            (*shape).width = width as c_int;
            (*shape).height = height as c_int;
            let copied = (functions.avcodec_parameters_to_context)(coder.context, parameters);
            (functions.avcodec_parameters_free)(&mut parameters);
            coder.set_bitrate(bitrate, frame_rate);
            let rate = format!("1/{frame_rate}\0");
            // In parts of a picture at the same time, which costs a little quality.
            let threads = match width * height {
                0..=400_000 => 1,
                400_001..=1_000_000 => 2,
                _ => 4,
            };
            for (name, value) in [
                // Only when asked for.
                (c"g", 1 << 20),
                (c"bf", 0),
                (c"threads", threads),
                (c"slices", threads),
                // As the pictures are converted: Rec. 601 in the usual range.
                (c"colorspace", 6),
                (c"color_range", 1),
                // Of those that exist only in one of the two, the other does not mind.
                (c"forced-idr", 1),
                (c"sc_threshold", 0),
                (c"allow_skip_frames", 1),
            ] {
                (functions.av_opt_set_int)(coder.context, name.as_ptr(), value, 1);
            }
            let profile = if coder.flexible { c"baseline" } else { c"constrained_baseline" };
            for (name, value) in [
                (c"time_base", CStr::from_bytes_with_nul(rate.as_bytes()).unwrap_or(c"1/30")),
                (c"preset", c"veryfast"),
                (c"tune", c"zerolatency"),
                (c"profile", profile),
            ] {
                (functions.av_opt_set)(coder.context, name.as_ptr(), value.as_ptr(), 1);
            }
            if copied < 0 || (functions.avcodec_open2)(coder.context, info, ptr::null_mut()) < 0 {
                return Err(Failed(format!("could not start {name:?}")));
            }
            (*coder.frame).width = width as c_int;
            (*coder.frame).height = height as c_int;
            (*coder.frame).format = 0;
            if (functions.av_frame_get_buffer)(coder.frame, 0) < 0 {
                return Err(Failed("out of memory".into()));
            }
            Ok(coder)
        }
    }

    fn set_bitrate(&self, bitrate: u32, frame_rate: u32) {
        // What counts is the room for each picture.
        let bitrate = i64::from(bitrate) * i64::from(self.started_rate) / i64::from(frame_rate);
        for (name, value) in [(c"b", bitrate), (c"maxrate", bitrate), (c"bufsize", bitrate / 2)] {
            // SAFETY: the context is there, and these are only numbers in it.
            unsafe { (self.functions.av_opt_set_int)(self.context, name.as_ptr(), value, 0) };
        }
    }

    fn fill(&mut self, pixels: &[u8]) -> Result<(), Failed> {
        let (width, height) = (self.width as usize, self.height as usize);
        // SAFETY: the frame has three planes, of which each has a line of at least this length
        // for each line that is copied. FFmpeg copies them first if it still needs the old ones.
        unsafe {
            if (self.functions.av_frame_make_writable)(self.frame) < 0 {
                return Err(Failed("out of memory".into()));
            }
            let mut rest = pixels;
            for (plane, divide) in [(0, 1), (1, 2), (2, 2)] {
                let (length, lines) = (width / divide, height / divide);
                let (now, later) = rest
                    .split_at_checked(length * lines)
                    .ok_or_else(|| Failed("a picture without all its parts".into()))?;
                rest = later;
                let start = (*self.frame).data[plane];
                let line = (*self.frame).line[plane] as usize;
                for (at, from) in now.chunks_exact(length).enumerate() {
                    ptr::copy_nonoverlapping(from.as_ptr(), start.add(at * line), length);
                }
            }
        }
        Ok(())
    }
}

impl Drop for H264 {
    fn drop(&mut self) {
        // SAFETY: they were made in `new`. FFmpeg accepts null here.
        unsafe {
            (self.functions.av_frame_free)(&mut self.frame);
            (self.functions.av_packet_free)(&mut self.packet);
            (self.functions.avcodec_free_context)(&mut self.context);
        }
    }
}

impl Coder for H264 {
    fn encode(
        &mut self,
        pixels: &[u8],
        pts: Micros,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), Failed> {
        self.fill(pixels)?;
        // SAFETY: the frame is filled. What is in the packet stays until it is given back.
        unsafe {
            // 1 is a key picture, 0 leaves it to the encoder.
            let kind = usize::from(self.version < 62);
            (*self.frame).key_or_type[kind] = c_int::from(key);
            (*self.frame).pts = self.count;
            self.count += 1;
            let sent = (self.functions.avcodec_send_frame)(self.context, self.frame);
            if sent < 0 {
                return Err(Failed(format!("FFmpeg error {sent}")));
            }
            while (self.functions.avcodec_receive_packet)(self.context, self.packet) >= 0 {
                let packet = &*self.packet;
                let data = if packet.data.is_null() || packet.size <= 0 {
                    Bytes::new()
                } else {
                    let data = std::slice::from_raw_parts(packet.data, packet.size as usize);
                    Bytes::copy_from_slice(data)
                };
                (self.functions.av_packet_unref)(self.packet);
                // Pictures can be left out.
                if data.is_empty() {
                    continue;
                }
                let units = || live::start_codes(&data);
                let key = units().any(|unit| avc::kind(unit) == avc::START);
                let sequence = units().find(|unit| avc::kind(unit) == avc::SEQUENCE);
                // Also shows if the parameters had another shape in this version.
                let size = sequence.map(avc::size);
                if size.is_some_and(|size| size != Some((self.width, self.height)))
                    || key && size.is_none()
                {
                    return Err(Failed("FFmpeg encodes something else".into()));
                }
                out.push(EncodedPicture { pts, key, width: self.width, height: self.height, data });
            }
        }
        Ok(())
    }

    fn set(&mut self, bitrate: u32, frame_rate: u32) -> bool {
        if self.flexible {
            self.set_bitrate(bitrate, frame_rate);
        }
        self.flexible
    }
}
