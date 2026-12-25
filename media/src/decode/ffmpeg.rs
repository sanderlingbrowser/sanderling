//! Decodes with the FFmpeg that Linux has installed, if it has. Nothing of FFmpeg comes with
//! Sanderling, and other systems do not use this.
//!
//! Only the parts of FFmpeg's structures are used that are the same from version 4.4 to 9.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use bytes::Bytes;
use servo_base::generic_channel::GenericSharedMemory;
use servo_media_player::video::{VideoColor, VideoMatrix};

use super::{AudioDecoder, Failed, Picture, Sound, VideoDecoder, picture_size};
use crate::format::{Codec, Sample, Track};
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
    data: [*const u8; 8],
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

#[repr(C)]
struct Parameters {
    kind: c_int,
    id: c_int,
    tag: u32,
    extra: *mut u8,
    extra_size: c_int,
}

library::functions! {
    avcodec_find_decoder_by_name(*const c_char) -> *const CodecInfo;
    avcodec_alloc_context3(*const CodecInfo) -> Object;
    avcodec_free_context(*mut Object);
    avcodec_parameters_alloc() -> *mut Parameters;
    avcodec_parameters_free(*mut *mut Parameters);
    avcodec_parameters_to_context(Object, *const Parameters) -> c_int;
    avcodec_open2(Object, *const CodecInfo, *mut Object) -> c_int;
    avcodec_send_packet(Object, *const Packet) -> c_int;
    avcodec_receive_frame(Object, *mut Frame) -> c_int;
    avcodec_flush_buffers(Object);
    av_packet_alloc() -> *mut Packet;
    av_packet_free(*mut *mut Packet);
    av_frame_alloc() -> *mut Frame;
    av_frame_free(*mut *mut Frame);
    av_mallocz(usize) -> *mut u8;
    av_opt_get_int(Object, *const c_char, c_int, *mut i64) -> c_int;
    av_opt_set_int(Object, *const c_char, i64, c_int) -> c_int;
    av_log_set_level(c_int);
}

/// The versions of libavcodec and libavutil that belong together, newest first.
fn load() -> Option<Functions> {
    (58..=63).rev().find_map(|version| {
        // SAFETY: FFmpeg's libraries do nothing when they are loaded, and the functions have
        // these types in all of these versions.
        unsafe {
            let codec = library::open(&[&format!("libavcodec.so.{version}")])?;
            let util = library::open(&[&format!("libavutil.so.{}", version - 2)])?;
            Functions::find(&[codec, util])
        }
    })
}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| {
            let functions = load();
            if let Some(functions) = &functions {
                // SAFETY: only sets a number. Damaged files are not worth a message.
                unsafe { (functions.av_log_set_level)(8) };
            }
            functions
        })
        .as_ref()
}

fn names(codec: Codec) -> &'static [&'static CStr] {
    match codec {
        // Fedora leaves out FFmpeg's own decoder.
        Codec::H264 => &[c"h264", c"libopenh264"],
        Codec::Vp8 => &[c"vp8", c"libvpx"],
        Codec::Vp9 => &[c"vp9", c"libvpx-vp9"],
        Codec::Av1 => &[c"libdav1d", c"av1"],
        Codec::Aac => &[c"aac", c"libfdk_aac"],
        Codec::Opus => &[c"opus", c"libopus"],
        Codec::Pcm => &[],
    }
}

fn find(codec: Codec) -> Option<(&'static Functions, *const CodecInfo)> {
    let functions = functions()?;
    names(codec)
        .iter()
        // SAFETY: the names end with a zero.
        .map(|name| unsafe { (functions.avcodec_find_decoder_by_name)(name.as_ptr()) })
        .find(|info| !info.is_null())
        .map(|info| (functions, info))
}

pub fn supports(codec: Codec) -> bool {
    find(codec).is_some()
}

/// Each one takes memory, but one or two do not keep up with large pictures.
fn threads(track: &Track) -> u32 {
    let processors = std::thread::available_parallelism().map_or(2, |count| count.get() as u32);
    let wanted = match track.width * track.height {
        0..=1_000_000 => 2,
        1_000_001..=2_500_000 => 4,
        _ => 8,
    };
    wanted.min(processors).max(2)
}

struct Decoder {
    functions: &'static Functions,
    context: Object,
    packet: *mut Packet,
    frame: *mut Frame,
}

// SAFETY: FFmpeg's objects may be used from any thread, though not from two at once.
unsafe impl Send for Decoder {}

impl Decoder {
    fn new(track: &Track) -> Result<Self, Failed> {
        let (functions, info) =
            find(track.codec).ok_or_else(|| Failed(format!("no decoder for {:?}", track.codec)))?;
        // SAFETY: every object is made by FFmpeg, checked, and freed by `drop`.
        unsafe {
            let decoder = Self {
                functions,
                context: (functions.avcodec_alloc_context3)(info),
                packet: (functions.av_packet_alloc)(),
                frame: (functions.av_frame_alloc)(),
            };
            let mut parameters = (functions.avcodec_parameters_alloc)();
            let extra = (functions.av_mallocz)(track.config.len() + 64);
            if decoder.context.is_null()
                || decoder.packet.is_null()
                || decoder.frame.is_null()
                || parameters.is_null()
                || extra.is_null()
            {
                return Err(Failed("out of memory".into()));
            }
            ptr::copy_nonoverlapping(track.config.as_ptr(), extra, track.config.len());
            (*parameters).kind = (*info).kind;
            (*parameters).id = (*info).id;
            (*parameters).extra = extra;
            (*parameters).extra_size = track.config.len() as c_int;
            let copied = (functions.avcodec_parameters_to_context)(decoder.context, parameters);
            (functions.avcodec_parameters_free)(&mut parameters);
            for (name, value) in [
                (c"ar", track.sample_rate),
                (c"ac", track.channels),
                (c"threads", threads(track)),
            ] {
                (functions.av_opt_set_int)(decoder.context, name.as_ptr(), value.into(), 0);
            }
            if copied < 0 || (functions.avcodec_open2)(decoder.context, info, ptr::null_mut()) < 0 {
                return Err(Failed(format!("could not start {:?}", track.codec)));
            }
            Ok(decoder)
        }
    }

    fn send(&mut self, data: Option<(&Bytes, i64)>) -> Result<(), Failed> {
        // SAFETY: FFmpeg copies the data, as the packet has no buffer of its own.
        let result = unsafe {
            match data {
                Some((data, pts)) => {
                    (*self.packet).data = data.as_ptr();
                    (*self.packet).size = data.len() as c_int;
                    (*self.packet).pts = pts;
                    (*self.packet).dts = i64::MIN;
                    let result = (self.functions.avcodec_send_packet)(self.context, self.packet);
                    (*self.packet).data = ptr::null();
                    (*self.packet).size = 0;
                    result
                },
                None => (self.functions.avcodec_send_packet)(self.context, ptr::null()),
            }
        };
        if result < 0 { Err(Failed(format!("FFmpeg error {result}"))) } else { Ok(()) }
    }

    fn receive(&mut self) -> Option<&Frame> {
        // SAFETY: the frame stays valid until the next call.
        unsafe {
            ((self.functions.avcodec_receive_frame)(self.context, self.frame) >= 0)
                .then(|| &*self.frame)
        }
    }

    fn option(&self, name: &CStr) -> i64 {
        let mut value = 0;
        // SAFETY: the context is open.
        unsafe { (self.functions.av_opt_get_int)(self.context, name.as_ptr(), 0, &mut value) };
        value
    }

    fn pictures(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        while self.receive().is_some() {
            let full_range = self.option(c"color_range") == 2;
            let matrix = self.option(c"colorspace");
            // SAFETY: `receive` has filled it.
            let frame = unsafe { &*self.frame };
            let (width, height) = (frame.width as usize, frame.height as usize);
            let half = (width.div_ceil(2), height.div_ceil(2));
            let mut pixels = Vec::with_capacity(picture_size(width as u32, height as u32));
            // SAFETY: the formats say how many planes there are and how large each is.
            let row = |plane: usize, row: usize, length: usize| unsafe {
                let start = frame.data[plane].offset(frame.line[plane] as isize * row as isize);
                std::slice::from_raw_parts(start, length)
            };
            for y in 0..height {
                pixels.extend_from_slice(row(0, y, width));
            }
            for y in 0..half.1 {
                match frame.format {
                    0 | 12 => {
                        let pairs = row(1, y, half.0).iter().zip(row(2, y, half.0));
                        pixels.extend(pairs.flat_map(|(blue, red)| [*blue, *red]));
                    },
                    23 => pixels.extend_from_slice(row(1, y, half.0 * 2)),
                    other => return Err(Failed(format!("pixel format {other}"))),
                }
            }
            out.push(Picture {
                pts: frame.pts,
                width: width as u32,
                height: height as u32,
                pixels: GenericSharedMemory::from_vec(pixels),
                alpha: None,
                color: VideoColor {
                    matrix: match matrix {
                        5 | 6 => VideoMatrix::Rec601,
                        9 | 10 => VideoMatrix::Rec2020,
                        1 => VideoMatrix::Rec709,
                        _ if height < 720 => VideoMatrix::Rec601,
                        _ => VideoMatrix::Rec709,
                    },
                    full_range: full_range || frame.format == 12,
                },
            });
        }
        Ok(())
    }

    fn flush(&mut self) {
        // SAFETY: the context is open.
        unsafe { (self.functions.avcodec_flush_buffers)(self.context) };
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: they were made in `new`. FFmpeg accepts null here.
        unsafe {
            (self.functions.av_frame_free)(&mut self.frame);
            (self.functions.av_packet_free)(&mut self.packet);
            (self.functions.avcodec_free_context)(&mut self.context);
        }
    }
}

impl VideoDecoder for Decoder {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        self.send(Some((&sample.data, sample.pts)))?;
        self.pictures(out)
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        self.send(None)?;
        self.pictures(out)
    }

    fn flush(&mut self) {
        Decoder::flush(self);
    }
}

struct SoundDecoder(Decoder);

impl AudioDecoder for SoundDecoder {
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> Result<(), Failed> {
        out.samples.clear();
        self.0.send(Some((&sample.data, sample.pts)))?;
        out.rate = self.0.option(c"ar") as u32;
        while let Some(frame) = self.0.receive() {
            let count = frame.samples as usize;
            if count == 0 {
                continue;
            }
            let size = if frame.format == 1 { 2 } else { 4 };
            let channels = match frame.format {
                // Interleaved. The line may be a bit longer than what is in it.
                1 | 3 => frame.line[0] as usize / (count * size),
                // One pointer for each channel, then null, as there are at most eight.
                _ => frame.data.iter().take_while(|plane| !plane.is_null()).count(),
            };
            match frame.format {
                1 | 3 => {
                    out.channels = channels as u32;
                    // SAFETY: the first plane has `count` samples for each channel.
                    unsafe {
                        if frame.format == 1 {
                            let data = frame.data[0].cast::<i16>();
                            let samples = std::slice::from_raw_parts(data, count * channels);
                            out.samples.extend(samples.iter().map(|value| f32::from(*value) / 32768.0));
                        } else {
                            let data = frame.data[0].cast::<f32>();
                            let samples = std::slice::from_raw_parts(data, count * channels);
                            out.samples.extend_from_slice(samples);
                        }
                    }
                },
                8 => {
                    out.channels = channels as u32;
                    for position in 0..count {
                        for channel in &frame.data[..channels] {
                            // SAFETY: each plane has `count` samples.
                            out.samples.push(unsafe { *channel.cast::<f32>().add(position) });
                        }
                    }
                },
                other => return Err(Failed(format!("sample format {other}"))),
            }
        }
        Ok(())
    }

    fn flush(&mut self) {
        self.0.flush();
    }
}

pub fn video(track: &Track, _: bool) -> Result<Box<dyn VideoDecoder>, Failed> {
    Ok(Box::new(Decoder::new(track)?))
}

pub fn audio(track: &Track) -> Result<Box<dyn AudioDecoder>, Failed> {
    Ok(Box::new(SoundDecoder(Decoder::new(track)?)))
}
