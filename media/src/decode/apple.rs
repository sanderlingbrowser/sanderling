//! Decodes with VideoToolbox and AudioToolbox, which come with macOS and have its codecs, on the
//! graphics chip if it can. So Sanderling comes with no codecs of its own.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, MutexGuard, Once};

use bytes::Bytes;
use objc2_audio_toolbox::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_video_toolbox::*;
use servo_base::generic_channel::GenericSharedMemoryPool;
use servo_media_player::video::{VideoColor, VideoMatrix};

use super::avc::{self, HevcPicture, Order};
use super::{
    Ability, AudioDecoder, Failed, Picture, Pixels, Profile, Sound, VideoDecoder, avc_sets,
    hevc_sets, picture_size,
};
use crate::demux::webm::opus_duration;
use crate::format::{Codec, Micros, SECOND, Sample, Track};

fn check(what: &str, status: i32) -> Result<(), Failed> {
    if status == 0 { Ok(()) } else { Err(Failed(format!("{what}: error {status}"))) }
}

pub fn supports(codec: Codec) -> bool {
    match codec {
        // Part of every macOS.
        Codec::H264 | Codec::Hevc | Codec::Aac => true,
        Codec::Vp9 => {
            // Older computers may not have it, and only an attempt tells.
            let format = Format::of(kCMVideoCodecType_VP9, 640, 360, Some(("vpcC", &VP9_SMALL)));
            format.is_ok_and(|format| Session::new(&format, false).is_ok())
        },
        Codec::Av1 => {
            // There is no decoder for the processor. A virtual Mac says yes to this although it has
            // none, so here too only an attempt tells.
            // SAFETY: no preconditions.
            let in_chip = unsafe { VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1) };
            let format = Format::of(kCMVideoCodecType_AV1, 320, 180, Some(("av1C", &AV1_SMALL)));
            in_chip && format.is_ok_and(|format| Session::new(&format, false).is_ok())
        },
        Codec::Opus => {
            let input = opus_format(960, 2);
            Converter::new(&input, 48_000, 2).is_ok()
        },
        Codec::Vp8 | Codec::Pcm => false,
    }
}

/// What the chip decodes. macOS does not say up to which size. These are what all chips do that have
/// the codec at all.
pub fn abilities() -> Vec<Ability> {
    register_more_decoders();
    let known = [
        (kCMVideoCodecType_H264, Profile::H264Baseline, (4096, 2304)),
        (kCMVideoCodecType_H264, Profile::H264Main, (4096, 2304)),
        (kCMVideoCodecType_H264, Profile::H264High, (4096, 2304)),
        (kCMVideoCodecType_HEVC, Profile::Hevc, (4096, 2304)),
        (kCMVideoCodecType_VP9, Profile::Vp9, (4096, 2304)),
        (kCMVideoCodecType_AV1, Profile::Av1, (8192, 4320)),
    ];
    known
        .into_iter()
        // SAFETY: no preconditions.
        .filter(|(codec, ..)| unsafe { VTIsHardwareDecodeSupported(*codec) })
        .filter(|(_, profile, _)| supports(profile.codec()))
        .map(|(_, profile, (width, height))| Ability { profile, width, height })
        .collect()
}

/// Some codecs have to be asked for once.
fn register_more_decoders() {
    static MORE_DECODERS: Once = Once::new();
    // SAFETY: no preconditions. Does nothing if there is none.
    MORE_DECODERS.call_once(|| unsafe {
        VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_VP9);
        VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_AV1);
    });
}

pub fn video(track: &Track, by_processor: bool) -> Result<Box<dyn VideoDecoder>, Failed> {
    Ok(Box::new(Video::new(track, by_processor)?))
}

pub fn audio(track: &Track) -> Result<Box<dyn AudioDecoder>, Failed> {
    Ok(Box::new(Audio::new(track)?))
}

/// What a decoder has to know about the pictures.
struct Format(CFRetained<CMVideoFormatDescription>);

impl Format {
    fn take(what: &str, status: i32, made: *const CMVideoFormatDescription) -> Result<Self, Failed> {
        check(what, status)?;
        let made = NonNull::new(made.cast_mut()).ok_or_else(|| Failed(format!("{what}: nothing")))?;
        // SAFETY: the functions that make one leave it to the caller to release it.
        Ok(Self(unsafe { CFRetained::from_raw(made) }))
    }

    /// `config` is a box as in an MP4 file, with its name.
    fn of(
        codec: CMVideoCodecType,
        width: u32,
        height: u32,
        config: Option<(&'static str, &[u8])>,
    ) -> Result<Self, Failed> {
        let extensions = config.map(|(name, data)| {
            let atoms = CFDictionary::from_slices(
                &[&*CFString::from_static_str(name)],
                &[&*CFData::from_bytes(data)],
            );
            // SAFETY: the name is there since macOS 10.7.
            let key = unsafe { kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms };
            CFDictionary::from_slices(&[key], &[&*atoms])
        });
        let mut made = ptr::null();
        // SAFETY: the extensions have the types that the documentation gives, and are copied.
        let status = unsafe {
            CMVideoFormatDescriptionCreate(
                None,
                codec,
                width.clamp(1, 16_384) as i32,
                height.clamp(1, 16_384) as i32,
                extensions.as_ref().map(|extensions| extensions.as_opaque()),
                NonNull::from(&mut made),
            )
        };
        Self::take("video format", status, made)
    }

    fn avc(sets: &[Vec<u8>], length: usize) -> Result<Self, Failed> {
        let starts: Vec<NonNull<u8>> = sets.iter().map(|set| NonNull::from(&set[..]).cast()).collect();
        let sizes: Vec<usize> = sets.iter().map(Vec::len).collect();
        if sets.is_empty() || sizes.contains(&0) {
            return Err(Failed("H.264 without parameters".into()));
        }
        let mut made = ptr::null();
        // SAFETY: both lists have as many entries as is said, and are copied.
        let status = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                sets.len(),
                NonNull::from(&starts[..]).cast(),
                NonNull::from(&sizes[..]).cast(),
                length as i32,
                NonNull::from(&mut made),
            )
        };
        Self::take("H.264 parameters", status, made)
    }
}

/// A picture as it comes from the decoder.
struct Decoded(CFRetained<CVImageBuffer>);

// SAFETY: it is not changed any more, and counting references works from any thread.
unsafe impl Send for Decoded {}

/// What the decoder has given since the last look.
#[derive(Default)]
struct Received {
    pictures: Vec<(Micros, Decoded)>,
    error: i32,
}

struct Session {
    session: CFRetained<VTDecompressionSession>,
    /// The decoder has the address of this, so it lives until the session has ended.
    received: Box<Mutex<Received>>,
}

/// VideoToolbox may call this on another thread. It must not panic.
unsafe extern "C-unwind" fn receive(
    received: *mut c_void,
    _: *mut c_void,
    status: i32,
    _: VTDecodeInfoFlags,
    picture: *mut CVImageBuffer,
    pts: CMTime,
    _: CMTime,
) {
    // SAFETY: it is the address that `Session::new` gave, and the session has not ended.
    let received = unsafe { &*received.cast::<Mutex<Received>>() };
    let mut received = received.lock().unwrap_or_else(|error| error.into_inner());
    if status != 0 {
        received.error = status;
    } else if let Some(picture) = NonNull::new(picture) {
        // SAFETY: it is valid during this call, and is kept longer by counting it.
        let picture = unsafe { CFRetained::retain(picture) };
        received.pictures.push((pts.value, Decoded(picture)));
    }
}

impl Session {
    fn new(format: &Format, by_processor: bool) -> Result<Self, Failed> {
        register_more_decoders();
        if by_processor {
            // Some codecs are only in the chip.
            if let Ok(session) = Self::with_chip(format, false) {
                return Ok(session);
            }
        }
        Self::with_chip(format, true)
    }

    fn with_chip(format: &Format, chip: bool) -> Result<Self, Failed> {
        let received = Box::new(Mutex::new(Received::default()));
        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(receive),
            decompressionOutputRefCon: ptr::from_ref(&*received).cast_mut().cast(),
        };
        // SAFETY: names of the system that are there since macOS 10.9 and earlier.
        let (chip_key, pixels_key) = unsafe {
            (
                kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
                kCVPixelBufferPixelFormatTypeKey,
            )
        };
        let decoder = CFDictionary::from_slices(&[chip_key], &[CFBoolean::new(chip)]);
        let pixels = CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
        let pixels = CFDictionary::from_slices(&[pixels_key], &[&*pixels]);
        let mut session = ptr::null_mut();
        // SAFETY: the dictionaries have the types that the documentation gives. The callback
        // gets an address that is valid as long as the session.
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format.0,
                Some(decoder.as_opaque()),
                Some(pixels.as_opaque()),
                &callback,
                NonNull::from(&mut session),
            )
        };
        check("video decoder", status)?;
        let session = NonNull::new(session).ok_or_else(|| Failed("no video decoder".into()))?;
        // SAFETY: it belongs to the caller.
        Ok(Self { session: unsafe { CFRetained::from_raw(session) }, received })
    }

    fn received(&self) -> MutexGuard<'_, Received> {
        self.received.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Returns the pictures in the order of decoding.
    fn decode(
        &self,
        format: &Format,
        data: &[u8],
        sample: &Sample,
    ) -> Result<Vec<(Micros, Decoded)>, Failed> {
        let input = sample_buffer(format, data, sample)?;
        // SAFETY: without flags, the decoder has given all it has when this returns.
        let status = unsafe {
            self.session.decode_frame(
                &input,
                VTDecodeFrameFlags(0),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let received = std::mem::take(&mut *self.received());
        check("decoding a picture", status)?;
        check("decoding a picture", received.error)?;
        Ok(received.pictures)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: after these, the callback is not called any more, and `received` can go.
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}

fn sample_buffer(
    format: &Format,
    data: &[u8],
    sample: &Sample,
) -> Result<CFRetained<CMSampleBuffer>, Failed> {
    if data.is_empty() {
        return Err(Failed("an empty sample".into()));
    }
    let mut block = ptr::null_mut();
    // SAFETY: without an address, it makes room itself, at once because of the flag. The data
    // is copied to that. What is made belongs to the caller.
    let block = unsafe {
        let status = CMBlockBuffer::create_with_memory_block(
            None,
            ptr::null_mut(),
            data.len(),
            None,
            ptr::null(),
            0,
            data.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        );
        check("room for a sample", status)?;
        let block = NonNull::new(block).ok_or_else(|| Failed("no room for a sample".into()))?;
        let block = CFRetained::from_raw(block);
        let start = NonNull::from(data).cast();
        check("a sample", CMBlockBuffer::replace_data_bytes(start, &block, 0, data.len()))?;
        block
    };
    let mut made = ptr::null_mut();
    let size = data.len();
    // SAFETY: there is one entry in each list. The result belongs to the caller.
    unsafe {
        let timing = CMSampleTimingInfo {
            duration: CMTime::new(sample.duration, SECOND as i32),
            presentationTimeStamp: CMTime::new(sample.pts, SECOND as i32),
            decodeTimeStamp: kCMTimeInvalid,
        };
        let status = CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(&format.0),
            1,
            1,
            &timing,
            1,
            &size,
            NonNull::from(&mut made),
        );
        check("a sample", status)?;
        let made = NonNull::new(made).ok_or_else(|| Failed("no sample".into()))?;
        Ok(CFRetained::from_raw(made))
    }
}

/// `av1C` of a film with 320 x 180 pixels, 8 bits each, with its sequence header.
const AV1_SMALL: [u8; 17] = [
    0x81, 0, 0x0c, 0, 0x0a, 0x0b, 0, 0, 0, 4, 0x3c, 0xfe, 0xcc, 2, 0xf8, 0, 0x40,
];

/// Contents of `vpcC` for 8 bits and colours at half the size, of a small picture. The
/// three numbers before the zeros say that the colours are not known.
const VP9_SMALL: [u8; 12] = [1, 0, 0, 0, 0, 31, 0x80, 2, 2, 2, 0, 0];

/// What a key picture in VP9 says about itself.
#[derive(Clone, Copy, PartialEq)]
struct Vp9 {
    width: u32,
    height: u32,
    space: u8,
    full_range: bool,
}

impl Vp9 {
    fn new(data: &[u8]) -> Option<Self> {
        let start = data.get(..10)?;
        // Two bits that are always the same, profile 0, a new picture that starts from nothing
        // and is shown or not, then three bytes that are always the same.
        if start[0] & 0b1111_1100 != 0b1000_0000 || start[1..4] != [0x49, 0x83, 0x42] {
            return None;
        }
        let bits = start[4..].iter().fold(0u64, |bits, byte| bits << 8 | u64::from(*byte));
        // 48 bits: 3 for the colours, 1 for the range, twice 16 for the size.
        let space = (bits >> 45) as u8;
        (space != 7).then_some(Self {
            width: (bits >> 28 & 0xffff) as u32 + 1,
            height: (bits >> 12 & 0xffff) as u32 + 1,
            space,
            full_range: bits >> 44 & 1 == 1,
        })
    }

    fn format(&self) -> Result<Format, Failed> {
        let mut config = VP9_SMALL;
        config[5] = match u64::from(self.width) * u64::from(self.height) {
            0..=245_760 => 30,
            245_761..=2_228_224 => 41,
            2_228_225..=8_912_896 => 51,
            _ => 61,
        };
        config[6] |= u8::from(self.full_range);
        let colors = match self.space {
            1 => 6,
            2 => 1,
            3 => 6,
            4 => 7,
            5 => 9,
            _ => 2,
        };
        config[7..10].fill(colors);
        if colors == 9 {
            // The curve has another number than the colours.
            config[8] = 14;
        }
        Format::of(kCMVideoCodecType_VP9, self.width, self.height, Some(("vpcC", &config)))
    }
}

struct Video {
    codec: Codec,
    by_processor: bool,
    /// Missing until the first key picture if only that says what is needed.
    decoder: Option<(Format, Session)>,
    /// For H.264: the parameter sets, and how long the lengths are.
    sets: Vec<Vec<u8>>,
    length: usize,
    vp9: Option<Vp9>,
    /// For HEVC: whether nothing was decoded since a jump, and whether the pictures that need what
    /// was before it are left out. The decoder would call them damaged.
    jumped: bool,
    leaves_out: bool,
    live: bool,
    order: Order<Picture>,
    /// How many samples in a row gave no picture.
    empty: u32,
    memory: GenericSharedMemoryPool,
}

/// Some samples are not meant to be shown, but never so many in a row.
const MOST_EMPTY: u32 = 8;

impl Video {
    fn new(track: &Track, by_processor: bool) -> Result<Self, Failed> {
        let mut video = Self {
            codec: track.codec,
            by_processor,
            decoder: None,
            sets: Vec::new(),
            length: 4,
            vp9: None,
            jumped: true,
            leaves_out: false,
            live: track.live,
            order: Order::new(),
            empty: 0,
            memory: GenericSharedMemoryPool::default(),
        };
        match track.codec {
            Codec::H264 => {
                (video.sets, video.length) =
                    avc_sets(&track.config).ok_or_else(|| Failed("damaged H.264 parameters".into()))?;
                // Some streams have them only in the samples.
                if !video.sets.is_empty() {
                    video.start_avc()?;
                }
            },
            Codec::Vp9 => {},
            Codec::Hevc => {
                let sets;
                (sets, video.length) =
                    hevc_sets(&track.config).ok_or_else(|| Failed("damaged HEVC parameters".into()))?;
                let depth = |set: &Vec<u8>| (avc::hevc_kind(set) == 33).then(|| avc::hevc_reordered(set));
                video.order.depth = sets.iter().filter_map(depth).max().unwrap_or(16);
                let config = Some(("hvcC", &track.config[..]));
                let format = Format::of(kCMVideoCodecType_HEVC, track.width, track.height, config)?;
                video.start(format)?;
            },
            Codec::Av1 if !track.config.is_empty() => {
                let config = Some(("av1C", &track.config[..]));
                let format = Format::of(kCMVideoCodecType_AV1, track.width, track.height, config)?;
                video.start(format)?;
            },
            codec => return Err(Failed(format!("no decoder for {codec:?}"))),
        }
        Ok(video)
    }

    fn start(&mut self, format: Format) -> Result<(), Failed> {
        // The old one goes first, to have the memory of only one at a time.
        self.decoder = None;
        let session = Session::new(&format, self.by_processor)?;
        self.decoder = Some((format, session));
        Ok(())
    }

    fn start_avc(&mut self) -> Result<(), Failed> {
        let depth = |set: &Vec<u8>| (avc::kind(set) == avc::SEQUENCE).then(|| avc::reordered(set));
        let depth = self.sets.iter().filter_map(depth).max().unwrap_or(16);
        self.order.depth = if self.live { 0 } else { depth };
        self.start(Format::avc(&self.sets, self.length)?)
    }

    /// Takes the parameter sets out of a sample, as this decoder wants them only at its start.
    /// Returns what is left, and whether it is a picture where everything starts anew.
    fn look_at_avc(&mut self, data: &Bytes) -> Result<(Bytes, bool), Failed> {
        let is_set = |unit: &[u8]| matches!(avc::kind(unit), avc::SEQUENCE | avc::PICTURES);
        let first = avc::units(data, self.length).any(|unit| avc::kind(unit) == avc::START);
        if !avc::units(data, self.length).any(is_set) {
            return Ok((data.clone(), first));
        }
        let mut changed = false;
        let mut rest = Vec::with_capacity(data.len());
        for unit in avc::units(data, self.length) {
            if !is_set(unit) {
                rest.extend_from_slice(&(unit.len() as u32).to_be_bytes()[4 - self.length..]);
                rest.extend_from_slice(unit);
                continue;
            }
            let key = |set: &[u8]| (avc::kind(set), avc::id(set));
            match self.sets.iter_mut().find(|set| key(set) == key(unit)) {
                Some(set) if set == unit => {},
                Some(set) => {
                    changed = true;
                    *set = unit.to_vec();
                },
                None => {
                    changed = true;
                    self.sets.push(unit.to_vec());
                },
            }
        }
        if changed {
            self.start_avc()?;
        }
        Ok((rest.into(), first))
    }

    fn send(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        let (data, first) = match self.codec {
            Codec::H264 => self.look_at_avc(&sample.data)?,
            Codec::Hevc => {
                let picture = avc::hevc_picture(&sample.data, self.length);
                if std::mem::take(&mut self.jumped) {
                    self.leaves_out = picture == HevcPicture::Start;
                } else if picture == HevcPicture::Early && self.leaves_out {
                    return Ok(());
                } else if picture != HevcPicture::Early {
                    self.leaves_out = false;
                }
                (sample.data.clone(), picture == HevcPicture::First)
            },
            Codec::Vp9 => {
                if let Some(new) = Vp9::new(&sample.data)
                    && self.vp9 != Some(new)
                {
                    self.vp9 = None;
                    self.start(new.format()?)?;
                    self.vp9 = Some(new);
                }
                (sample.data.clone(), false)
            },
            _ => (sample.data.clone(), false),
        };
        if data.is_empty() {
            // Only had parameters.
            return Ok(());
        }
        let Some((format, session)) = &self.decoder else {
            return Err(Failed("no key picture yet".into()));
        };
        let pictures = session.decode(format, &data, sample)?;
        self.empty = if pictures.is_empty() { self.empty + 1 } else { 0 };
        if self.empty > MOST_EMPTY {
            return Err(Failed(format!("no picture from {} samples, and no error", self.empty)));
        }
        for (pts, picture) in pictures {
            let picture = copy(&picture.0, pts, &mut self.memory)?;
            out.extend(self.order.push(pts, picture, first));
        }
        Ok(())
    }
}

impl VideoDecoder for Video {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        let result = self.send(sample, out);
        if result.is_err() {
            // Those before are good, and nothing follows them.
            out.extend(self.order.finish());
        }
        result
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        out.extend(self.order.finish());
        Ok(())
    }

    fn flush(&mut self) {
        // The decoder itself holds nothing back, and starts again with the next key picture.
        self.order.clear();
        self.jumped = true;
    }
}

/// Copies the picture out of the decoder's memory.
fn copy(
    buffer: &CVPixelBuffer,
    pts: Micros,
    memory: &mut GenericSharedMemoryPool,
) -> Result<Picture, Failed> {
    let format = CVPixelBufferGetPixelFormatType(buffer);
    let full_range = format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
    if !full_range && format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange {
        return Err(Failed(format!("pixel format {format:#x}")));
    }
    let (width, height) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
    let planes = [(width, height), (width.div_ceil(2) * 2, height.div_ceil(2))];
    let only_read = CVPixelBufferLockFlags::ReadOnly;
    let size = picture_size(width as u32, height as u32);
    let without = || Failed("a picture without all its parts".into());
    if size == 0 {
        return Err(without());
    }
    // SAFETY: the planes can be read until the lock is gone. They are as large as is checked.
    let pixels = unsafe {
        check("reading a picture", CVPixelBufferLockBaseAddress(buffer, only_read))?;
        let pixels = memory.filled(size, |pixels| {
            let mut pixels = Pixels(pixels);
            for (plane, (length, lines)) in planes.iter().enumerate() {
                let start = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
                let pitch = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
                if start.is_null()
                    || pitch < *length
                    || CVPixelBufferGetHeightOfPlane(buffer, plane) < *lines
                {
                    return Err(without());
                }
                for line in 0..*lines {
                    pixels.put(std::slice::from_raw_parts(start.add(line * pitch), *length));
                }
            }
            Ok(())
        });
        CVPixelBufferUnlockBaseAddress(buffer, only_read);
        pixels?
    };
    // SAFETY: the names are there since macOS 10.4, or 10.11 for the last.
    let matrix = unsafe {
        let matrix = buffer.attachment(kCVImageBufferYCbCrMatrixKey, ptr::null_mut());
        let is = |name: &CFString| {
            let name: &CFType = name.as_ref();
            matrix.as_deref() == Some(name)
        };
        if is(kCVImageBufferYCbCrMatrix_ITU_R_709_2) {
            VideoMatrix::Rec709
        } else if is(kCVImageBufferYCbCrMatrix_ITU_R_601_4) {
            VideoMatrix::Rec601
        } else if is(kCVImageBufferYCbCrMatrix_ITU_R_2020) {
            VideoMatrix::Rec2020
        } else if height >= 720 {
            VideoMatrix::Rec709
        } else {
            VideoMatrix::Rec601
        }
    };
    Ok(Picture {
        pts,
        width: width as u32,
        height: height as u32,
        pixels,
        alpha: None,
        color: VideoColor { matrix, full_range },
    })
}

/// One packet on its way into the converter. AudioToolbox keeps its address until it asks for
/// the next one, so this has a place of its own.
struct Packet {
    data: Bytes,
    description: AudioStreamPacketDescription,
    channels: u32,
    waiting: bool,
}

/// Says that there is nothing now, but may be later. It only must not be one of Apple's numbers.
const LATER: i32 = i32::from_be_bytes(*b"more");

/// Is called by AudioToolbox, on the same thread. It must not panic.
unsafe extern "C-unwind" fn give(
    _: AudioConverterRef,
    count: NonNull<u32>,
    buffers: NonNull<AudioBufferList>,
    descriptions: *mut *mut AudioStreamPacketDescription,
    packet: *mut c_void,
) -> i32 {
    // SAFETY: the last is the address that `fill` gave, and nothing else uses it meanwhile. The
    // others are valid during this call, except for the descriptions, which may be missing.
    unsafe {
        let packet = &mut *packet.cast::<Packet>();
        if !std::mem::take(&mut packet.waiting) {
            count.write(0);
            return LATER;
        }
        count.write(1);
        (*buffers.as_ptr()).mNumberBuffers = 1;
        (*buffers.as_ptr()).mBuffers[0] = AudioBuffer {
            mNumberChannels: packet.channels,
            mDataByteSize: packet.data.len() as u32,
            mData: packet.data.as_ptr().cast_mut().cast(),
        };
        if !descriptions.is_null() {
            descriptions.write(&mut packet.description);
        }
        0
    }
}

fn opus_format(frames: u32, channels: u32) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: 48_000.0,
        mFormatID: kAudioFormatOpus,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: frames,
        mBytesPerFrame: 0,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 0,
        mReserved: 0,
    }
}

struct Converter {
    converter: AudioConverterRef,
    /// Made by `Box::into_raw`, as the converter has its address too.
    packet: NonNull<Packet>,
    channels: u32,
    rate: u32,
}

impl Converter {
    fn new(input: &AudioStreamBasicDescription, rate: u32, channels: u32) -> Result<Self, Failed> {
        if rate == 0 || !(1..=8).contains(&channels) {
            return Err(Failed(format!("sound with {channels} channels at {rate} Hz")));
        }
        let mut input = *input;
        let mut output = AudioStreamBasicDescription {
            mSampleRate: rate.into(),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 4 * channels,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4 * channels,
            mChannelsPerFrame: channels,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let mut converter: AudioConverterRef = ptr::null_mut();
        // SAFETY: both formats are only read.
        let status = unsafe {
            AudioConverterNew(
                NonNull::from(&mut input),
                NonNull::from(&mut output),
                NonNull::from(&mut converter),
            )
        };
        check("sound decoder", status)?;
        if converter.is_null() {
            return Err(Failed("no sound decoder".into()));
        }
        let packet = Box::new(Packet {
            data: Bytes::new(),
            description: AudioStreamPacketDescription {
                mStartOffset: 0,
                mVariableFramesInPacket: 0,
                mDataByteSize: 0,
            },
            channels: input.mChannelsPerFrame,
            waiting: false,
        });
        let packet = NonNull::from(Box::leak(packet));
        let mut new = Self { converter, packet, channels, rate };
        // Otherwise the channels come in the order of the codec. The player wants left, right,
        // middle, bass, and then the others.
        let layout = match channels {
            3 => Some(kAudioChannelLayoutTag_MPEG_3_0_A),
            4 => Some(kAudioChannelLayoutTag_Quadraphonic),
            5 => Some(kAudioChannelLayoutTag_MPEG_5_0_A),
            6 => Some(kAudioChannelLayoutTag_MPEG_5_1_A),
            8 => Some(kAudioChannelLayoutTag_MPEG_7_1_A),
            _ => None,
        };
        if let Some(tag) = layout {
            // An `AudioChannelLayout` that has only a tag. The rest are zeros.
            let mut layout = [0u32; size_of::<AudioChannelLayout>() / 4];
            layout[0] = tag;
            // Better in the wrong order than not at all.
            let _ = new.set(kAudioConverterOutputChannelLayout, bytes_of(&layout));
        }
        Ok(new)
    }

    fn set(&mut self, property: AudioConverterPropertyID, data: &[u8]) -> Result<(), Failed> {
        // SAFETY: the data is copied.
        check("sound decoder's settings", unsafe {
            AudioConverterSetProperty(
                self.converter,
                property,
                data.len() as u32,
                NonNull::from(data).cast(),
            )
        })
    }

    fn decode(&mut self, data: &Bytes, out: &mut Vec<f32>) -> Result<(), Failed> {
        /// More than there is in any packet, so that one round is mostly enough.
        const FRAMES: usize = 6000;
        let channels = self.channels as usize;
        // SAFETY: the converter does not use the packet outside of the call below.
        unsafe {
            let packet = &mut *self.packet.as_ptr();
            packet.description.mDataByteSize = data.len() as u32;
            packet.data = data.clone();
            packet.waiting = true;
        }
        // Each round gives sound or is the last. The number is only for a broken decoder.
        for _ in 0..64 {
            let start = out.len();
            out.resize(start + FRAMES * channels, 0.0);
            let mut frames = FRAMES as u32;
            let mut buffers = AudioBufferList {
                mNumberBuffers: 1,
                mBuffers: [AudioBuffer {
                    mNumberChannels: self.channels,
                    mDataByteSize: (FRAMES * channels * 4) as u32,
                    mData: out[start..].as_mut_ptr().cast(),
                }],
            };
            // SAFETY: there is room for as many frames as is said, and `give` gets the packet.
            let status = unsafe {
                AudioConverterFillComplexBuffer(
                    self.converter,
                    Some(give),
                    self.packet.as_ptr().cast(),
                    NonNull::from(&mut frames),
                    NonNull::from(&mut buffers),
                    ptr::null_mut(),
                )
            };
            let frames = (frames as usize).min(FRAMES);
            out.truncate(start + frames * channels);
            if status == LATER || (status == 0 && frames == 0) {
                return Ok(());
            }
            if status != 0 {
                out.truncate(start);
                self.reset();
                return check("decoding sound", status);
            }
        }
        Err(Failed("the sound decoder does not stop".into()))
    }

    fn reset(&mut self) {
        // SAFETY: no preconditions.
        unsafe { AudioConverterReset(self.converter) };
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: the packet was made by a box, and only the converter still knew its address.
        unsafe {
            AudioConverterDispose(self.converter);
            drop(Box::from_raw(self.packet.as_ptr()));
        }
    }
}

fn bytes_of(numbers: &[u32]) -> &[u8] {
    // SAFETY: numbers have no gaps, and bytes can be anywhere.
    unsafe { std::slice::from_raw_parts(numbers.as_ptr().cast(), size_of_val(numbers)) }
}

struct Audio {
    converter: Option<Converter>,
    /// For Opus, whose converter is made for one length of packets.
    opus: Option<(Bytes, u32)>,
    frames: u32,
}

impl Audio {
    fn new(track: &Track) -> Result<Self, Failed> {
        match track.codec {
            Codec::Aac => Ok(Self { converter: Some(aac(track)?), opus: None, frames: 0 }),
            Codec::Opus => Ok(Self {
                converter: None,
                opus: Some((track.config.clone(), track.channels.max(1))),
                frames: 0,
            }),
            codec => Err(Failed(format!("no decoder for {codec:?}"))),
        }
    }
}

/// The `esds` box around an `AudioSpecificConfig`, without its header, which is what Apple's
/// decoder takes.
fn aac_config(config: &[u8]) -> Vec<u8> {
    fn part(tag: u8, contents: &[u8]) -> Vec<u8> {
        let size = contents.len() as u32;
        let mut part = vec![tag];
        part.extend([21, 14, 7].map(|shift| (size >> shift) as u8 & 0x7f | 0x80));
        part.push(size as u8 & 0x7f);
        part.extend_from_slice(contents);
        part
    }
    // MPEG-4 sound, and rates that are not known.
    let mut decoder = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    decoder.extend(part(5, config));
    let mut stream = vec![0, 0, 0];
    stream.extend(part(4, &decoder));
    part(3, &stream)
}

fn aac(track: &Track) -> Result<Converter, Failed> {
    let config = aac_config(&track.config);
    let plain = AudioStreamBasicDescription {
        mFormatID: kAudioFormatMPEG4AAC,
        mFramesPerPacket: 1024,
        mSampleRate: track.sample_rate.into(),
        ..opus_format(0, track.channels.max(1))
    };
    // The best that the configuration allows comes first: HE-AAC can also be played as LC, with
    // half of the frequencies missing.
    let mut formats = Vec::new();
    if !track.config.is_empty()
        && let Some(start) = NonNull::new(config.as_ptr().cast_mut())
    {
        let info = AudioFormatInfo {
            mASBD: plain,
            mMagicCookie: start.cast(),
            mMagicCookieSize: config.len() as u32,
        };
        let empty = AudioFormatListItem { mASBD: plain, mChannelLayoutTag: 0 };
        let mut list = [empty; 8];
        let mut size = size_of_val(&list) as u32;
        // SAFETY: there is room for as many bytes as is said, of which it says how many it used.
        let status = unsafe {
            AudioFormatGetProperty(
                kAudioFormatProperty_FormatList,
                size_of_val(&info) as u32,
                ptr::from_ref(&info).cast(),
                &mut size,
                list.as_mut_ptr().cast(),
            )
        };
        if status == 0 {
            let count = (size as usize / size_of::<AudioFormatListItem>()).min(list.len());
            formats.extend(list[..count].iter().map(|item| item.mASBD));
        }
    }
    formats.push(plain);
    let mut result = Err(Failed("no sound decoder".into()));
    for format in formats {
        result = Converter::new(&format, format.mSampleRate as u32, format.mChannelsPerFrame)
            .and_then(|mut converter| {
                if !track.config.is_empty() {
                    converter.set(kAudioConverterDecompressionMagicCookie, &config)?;
                }
                Ok(converter)
            });
        if result.is_ok() {
            break;
        }
    }
    result
}

impl AudioDecoder for Audio {
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> Result<(), Failed> {
        out.samples.clear();
        if sample.data.is_empty() {
            return Ok(());
        }
        if let Some((config, channels)) = &self.opus {
            let frames = (opus_duration(&sample.data) * 48_000 / SECOND) as u32;
            if self.converter.is_none() || frames != self.frames {
                let mut converter = Converter::new(&opus_format(frames, *channels), 48_000, *channels)?;
                if !config.is_empty() {
                    let set = converter.set(kAudioConverterDecompressionMagicCookie, config);
                    // One or two channels need nothing from it.
                    if *channels > 2 {
                        set?;
                    }
                }
                self.converter = Some(converter);
                self.frames = frames;
            }
        }
        let Some(converter) = &mut self.converter else {
            return Err(Failed("no sound decoder".into()));
        };
        (out.channels, out.rate) = (converter.channels, converter.rate);
        converter.decode(&sample.data, &mut out.samples)
    }

    fn flush(&mut self) {
        if let Some(converter) = &mut self.converter {
            converter.reset();
        }
    }
}
