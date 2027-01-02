//! Decodes with the FFmpeg that Linux has installed, if it has. Nothing of FFmpeg comes with
//! Sanderling, and other systems do not use this.
//!
//! Only the parts of FFmpeg's structures are used that are the same from version 4.4 to 9. For what
//! the graphics card needs beyond that, see [`super::card`].

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use bytes::Bytes;
use libloading::Library;
use servo_base::generic_channel::GenericSharedMemoryPool;
use servo_media_player::video::{VideoColor, VideoMatrix};

use super::card::{self, Card};
use super::{
    Ability, AudioDecoder, Failed, Picture, Pixels, Sound, VideoDecoder, picture_size,
};
use crate::format::{Codec, Sample, Track};
use crate::library;

pub type Object = *mut c_void;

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
pub struct Frame {
    data: [*const u8; 8],
    line: [c_int; 8],
    extended: *const *const u8,
    width: c_int,
    height: c_int,
    samples: c_int,
    pub format: c_int,
    /// Whether it is a key frame, and its type. Since version 8 only the type, and a gap at the
    /// end instead.
    key_or_type: [c_int; 2],
    aspect: [c_int; 2],
    pub pts: i64,
}

#[repr(C)]
pub struct CodecInfo {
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
    av_get_pix_fmt(*const c_char) -> c_int;
    av_log_set_level(c_int);
}

/// The version of libavcodec that is there, with the libavutil that belongs to it. Prefers newer ones.
pub fn libraries() -> Option<(u32, [&'static Library; 2])> {
    static LIBRARIES: OnceLock<Option<(u32, [&'static Library; 2])>> = OnceLock::new();
    *LIBRARIES.get_or_init(|| {
        (58..=63).rev().find_map(|version| {
            // SAFETY: FFmpeg's libraries do nothing when they are loaded.
            unsafe {
                let codec = library::open(&[&format!("libavcodec.so.{version}")])?;
                let util = library::open(&[&format!("libavutil.so.{}", version - 2)])?;
                Some((version, [codec, util]))
            }
        })
    })
}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| {
            let (_, libraries) = libraries()?;
            // SAFETY: the functions have these types in all of these versions. The last call only
            // sets a number: damaged files are not worth a message.
            unsafe {
                let functions = Functions::find(&libraries)?;
                (functions.av_log_set_level)(8);
                Some(functions)
            }
        })
        .as_ref()
}

/// The numbers of the formats that have more than eight bits. They differ between versions.
struct Deep {
    /// 10 bits in the lower part of 16, in three planes.
    planes: c_int,
    /// 10 bits in the upper part of 16, with the colours in pairs. Graphics cards give this.
    pairs: c_int,
}

fn deep(functions: &Functions) -> &'static Deep {
    static DEEP: OnceLock<Deep> = OnceLock::new();
    DEEP.get_or_init(|| {
        // SAFETY: the names end with a zero. A name that is not known gives -1, which no picture has.
        let number = |name: &CStr| unsafe { (functions.av_get_pix_fmt)(name.as_ptr()) };
        Deep { planes: number(c"yuv420p10le"), pairs: number(c"p010le") }
    })
}

fn names(codec: Codec) -> &'static [&'static CStr] {
    match codec {
        // Fedora leaves out FFmpeg's own decoder.
        Codec::H264 => &[c"h264", c"libopenh264"],
        Codec::Hevc => &[c"hevc"],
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

/// FFmpeg's own decoder, the only one that can use a graphics card.
pub fn on_card(codec: Codec) -> Option<*const CodecInfo> {
    let name = match codec {
        Codec::H264 => c"h264",
        Codec::Hevc => c"hevc",
        Codec::Vp8 => c"vp8",
        Codec::Vp9 => c"vp9",
        Codec::Av1 => c"av1",
        Codec::Aac | Codec::Opus | Codec::Pcm => return None,
    };
    // SAFETY: the name ends with a zero.
    let info = unsafe { (functions()?.avcodec_find_decoder_by_name)(name.as_ptr()) };
    (!info.is_null()).then_some(info)
}

/// Starts each decoder once. Some only then look for a library of their own.
pub fn prepare() {
    for codec in [
        Codec::H264,
        Codec::Hevc,
        Codec::Vp8,
        Codec::Vp9,
        Codec::Av1,
        Codec::Aac,
        Codec::Opus,
    ] {
        let track = Track {
            id: 0,
            codec,
            config: Bytes::new(),
            width: 16,
            height: 16,
            sample_rate: 48_000,
            channels: 2,
            alpha: false,
            live: false,
        };
        let _ = Decoder::new(&track, None);
    }
}

pub fn supports(codec: Codec) -> bool {
    find(codec).is_some()
}

/// `AVERROR(EAGAIN)` and `AVERROR_EOF`
const NOTHING_YET: c_int = -11;
const AT_END: c_int = -i32::from_le_bytes(*b"EOF ");

/// The painter has eight bits for each value, so the lowest `shift` bits of each go. Writes to every
/// `step`th place.
fn narrow(from: &[u8], shift: u32, to: &mut [u8], step: usize) {
    for (to, from) in to.iter_mut().step_by(step).zip(from.as_chunks().0) {
        let value = u32::from(u16::from_le_bytes(*from));
        *to = ((value + (1 << (shift - 1))) >> shift).min(255) as u8;
    }
}

struct Decoder {
    functions: &'static Functions,
    context: Object,
    packet: *mut Packet,
    frame: *mut Frame,
    /// The card that decodes, and where its pictures are copied to.
    card: Option<&'static Card>,
    copy: *mut Frame,
    memory: GenericSharedMemoryPool,
}

// SAFETY: FFmpeg's objects may be used from any thread, though not from two at once.
unsafe impl Send for Decoder {}

impl Decoder {
    fn new(track: &Track, card: Option<&'static Card>) -> Result<Self, Failed> {
        let found = match card {
            Some(_) => functions().zip(on_card(track.codec)),
            None => find(track.codec),
        };
        let (functions, info) =
            found.ok_or_else(|| Failed(format!("no decoder for {:?}", track.codec)))?;
        // SAFETY: every object is made by FFmpeg, checked, and freed by `drop`.
        unsafe {
            let decoder = Self {
                functions,
                context: (functions.avcodec_alloc_context3)(info),
                packet: (functions.av_packet_alloc)(),
                frame: (functions.av_frame_alloc)(),
                card,
                copy: (functions.av_frame_alloc)(),
                memory: GenericSharedMemoryPool::default(),
            };
            let mut parameters = (functions.avcodec_parameters_alloc)();
            let extra = (functions.av_mallocz)(track.config.len() + 64);
            if decoder.context.is_null()
                || decoder.packet.is_null()
                || decoder.frame.is_null()
                || decoder.copy.is_null()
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
            if let Some(card) = card {
                card.join(decoder.context)?;
            }
            for (name, value) in [
                (c"ar", track.sample_rate),
                (c"ac", track.channels),
                // With a card, more would only wait for each other.
                (c"threads", if card.is_some() { 1 } else { super::threads(track) }),
                // Parts of a picture at the same time, but not several pictures; no delay.
                (c"thread_type", if track.live { 2 } else { 3 }),
                (c"flags", if track.live { 1 << 19 } else { 0 }),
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
        (self.receive_result() >= 0).then(|| unsafe { &*self.frame })
    }

    fn receive_result(&mut self) -> c_int {
        // SAFETY: the context is open.
        unsafe { (self.functions.avcodec_receive_frame)(self.context, self.frame) }
    }

    fn option(&self, name: &CStr) -> i64 {
        let mut value = 0;
        // SAFETY: the context is open.
        unsafe { (self.functions.av_opt_get_int)(self.context, name.as_ptr(), 0, &mut value) };
        value
    }

    fn pictures(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        let deep = deep(self.functions);
        loop {
            match self.receive_result() {
                0.. => {},
                // The card may have failed. If there is only nothing left, that is no error.
                error if self.card.is_some() && !matches!(error, NOTHING_YET | AT_END) => {
                    return Err(Failed(format!("the graphics card failed: error {error}")));
                },
                _ => return Ok(()),
            }
            let full_range = self.option(c"color_range") == 2;
            let matrix = self.option(c"colorspace");
            // SAFETY: it has just been filled, and nothing else uses the two.
            let (frame, copy) = unsafe { (&mut *self.frame, &mut *self.copy) };
            let frame = match self.card {
                Some(card) => card.fetch(frame, copy)?,
                None => frame,
            };
            let (width, height) = (frame.width as usize, frame.height as usize);
            let half = (width.div_ceil(2), height.div_ceil(2));
            // SAFETY: the formats say how many planes there are and how large each is.
            let row = |plane: usize, row: usize, length: usize| unsafe {
                let start = frame.data[plane].offset(frame.line[plane] as isize * row as isize);
                std::slice::from_raw_parts(start, length)
            };
            let size = picture_size(width as u32, height as u32);
            let pixels = self.memory.filled(size, |pixels| {
                let mut pixels = Pixels(pixels);
                match frame.format {
                    0 | 12 | 23 => {
                        for y in 0..height {
                            pixels.put(row(0, y, width));
                        }
                    },
                    other if other == deep.planes || other == deep.pairs => {
                        let shift = if other == deep.planes { 2 } else { 8 };
                        for y in 0..height {
                            narrow(row(0, y, width * 2), shift, pixels.next(width), 1);
                        }
                    },
                    other => return Err(Failed(format!("pixel format {other}"))),
                }
                for y in 0..half.1 {
                    let pairs = pixels.next(half.0 * 2);
                    match frame.format {
                        0 | 12 => {
                            let colors = row(1, y, half.0).iter().zip(row(2, y, half.0));
                            for (pair, (blue, red)) in pairs.chunks_exact_mut(2).zip(colors) {
                                (pair[0], pair[1]) = (*blue, *red);
                            }
                        },
                        23 => pairs.copy_from_slice(row(1, y, half.0 * 2)),
                        other if other == deep.pairs => {
                            narrow(row(1, y, half.0 * 4), 8, pairs, 1);
                        },
                        _ => {
                            narrow(row(1, y, half.0 * 2), 2, pairs, 2);
                            narrow(row(2, y, half.0 * 2), 2, &mut pairs[1..], 2);
                        },
                    }
                }
                Ok(())
            })?;
            out.push(Picture {
                pts: frame.pts,
                width: width as u32,
                height: height as u32,
                pixels,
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
    }

    fn flush(&mut self) {
        // SAFETY: the context is open.
        unsafe { (self.functions.avcodec_flush_buffers)(self.context) };
        self.memory.clear();
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: they were made in `new`. FFmpeg accepts null here.
        unsafe {
            (self.functions.av_frame_free)(&mut self.frame);
            (self.functions.av_frame_free)(&mut self.copy);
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

/// Decodes on the graphics card, until that turns out not to work.
struct OnCard {
    decoder: Decoder,
    track: Track,
    /// What it got before its first picture. Until there is one, nobody has seen anything, and the
    /// processor can start again with these. The player does the same when it fails later.
    sent: Vec<Sample>,
    is_proven: bool,
}

/// No codec needs more samples for its first picture. The largest H.264 holds back 16.
const MOST_BEFORE_FIRST: usize = 40;
const MOST_BYTES_BEFORE_FIRST: usize = 64 << 20;

impl OnCard {
    fn settle(
        &mut self,
        result: Result<(), Failed>,
        at_end: bool,
        out: &mut Vec<Picture>,
        before: usize,
    ) -> Result<(), Failed> {
        self.is_proven |= out.len() > before;
        let error = match result {
            _ if self.decoder.card.is_none() || self.is_proven => {
                self.sent = Vec::new();
                return result;
            },
            Err(error) => error,
            Ok(()) if at_end && !self.sent.is_empty() => Failed("no picture until the end".into()),
            Ok(())
                if self.sent.len() > MOST_BEFORE_FIRST
                    || self.sent.iter().map(|sample| sample.data.len()).sum::<usize>()
                        > MOST_BYTES_BEFORE_FIRST =>
            {
                Failed("no pictures".into())
            },
            Ok(()) => return Ok(()),
        };
        log::info!("The graphics card cannot decode this {:?}: {}", self.track.codec, error.0);
        self.decoder = Decoder::new(&self.track, None)?;
        for sample in std::mem::take(&mut self.sent) {
            self.decoder.decode(&sample, out)?;
        }
        if at_end { self.decoder.finish(out) } else { Ok(()) }
    }
}

impl VideoDecoder for OnCard {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        if self.decoder.card.is_some() && !self.is_proven {
            self.sent.push(sample.clone());
        }
        let before = out.len();
        let result = self.decoder.decode(sample, out);
        self.settle(result, false, out, before)
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        let before = out.len();
        let result = self.decoder.finish(out);
        self.settle(result, true, out, before)
    }

    fn flush(&mut self) {
        self.sent.clear();
        self.decoder.flush();
    }
}

pub fn video(track: &Track, by_processor: bool) -> Result<Box<dyn VideoDecoder>, Failed> {
    let about = format!("{:?}, {}x{}", track.codec, track.width, track.height);
    if !by_processor && let Some(card) = card::get().filter(|card| card.takes(track)) {
        match Decoder::new(track, Some(card)) {
            Ok(decoder) => {
                log::info!("The graphics card decodes {about}");
                let track = track.clone();
                return Ok(Box::new(OnCard { decoder, track, sent: Vec::new(), is_proven: false }));
            },
            Err(error) => log::info!("The graphics card cannot decode {about}: {}", error.0),
        }
    }
    log::info!("The processor decodes {about}");
    Ok(Box::new(Decoder::new(track, None)?))
}

/// What the graphics card can decode.
pub fn abilities() -> Vec<Ability> {
    card::get().map(|card| card.abilities.clone()).unwrap_or_default()
}

pub fn audio(track: &Track) -> Result<Box<dyn AudioDecoder>, Failed> {
    Ok(Box::new(SoundDecoder(Decoder::new(track, None)?)))
}
