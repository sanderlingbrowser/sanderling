//! Encodes H.264 with VideoToolbox, on the chip if it can.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, MutexGuard};

use bytes::{BufMut, BytesMut};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_video_toolbox::*;

use super::{Coder, EncodedPicture};
use crate::decode::{Failed, avc};
use crate::format::{Micros, SECOND};

/// Part of every macOS.
pub fn supported() -> bool {
    true
}

pub fn h264(
    width: u32,
    height: u32,
    bitrate: u32,
    frame_rate: u32,
    by_processor: bool,
) -> Result<Box<dyn Coder>, Failed> {
    let make = |chip| H264::new(width, height, bitrate, frame_rate, chip);
    let coder = if by_processor { make(false).or_else(|_| make(true)) } else { make(true) };
    Ok(Box::new(coder?))
}

fn check(what: &str, status: i32) -> Result<(), Failed> {
    if status == 0 { Ok(()) } else { Err(Failed(format!("{what}: error {status}"))) }
}

/// What the encoder has given since the last look.
#[derive(Default)]
struct Received {
    samples: Vec<Encoded>,
    error: i32,
}

struct Encoded(CFRetained<CMSampleBuffer>);

// SAFETY: it is not changed any more, and counting references works from any thread.
unsafe impl Send for Encoded {}

struct H264 {
    session: CFRetained<VTCompressionSession>,
    /// The encoder has the address of this, so it lives until the session has ended.
    received: Box<Mutex<Received>>,
    width: u32,
    height: u32,
}

/// VideoToolbox may call this on another thread. It must not panic.
unsafe extern "C-unwind" fn receive(
    received: *mut c_void,
    _: *mut c_void,
    status: i32,
    _: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: it is the address that `H264::new` gave, and the session has not ended.
    let received = unsafe { &*received.cast::<Mutex<Received>>() };
    let mut received = received.lock().unwrap_or_else(|error| error.into_inner());
    if status != 0 {
        received.error = status;
    } else if let Some(sample) = NonNull::new(sample) {
        // None means that a picture was left out.
        // SAFETY: it is valid during this call, and is kept longer by counting it.
        received.samples.push(Encoded(unsafe { CFRetained::retain(sample) }));
    }
}

impl H264 {
    fn new(
        width: u32,
        height: u32,
        bitrate: u32,
        frame_rate: u32,
        chip: bool,
    ) -> Result<Self, Failed> {
        let received = Box::new(Mutex::new(Received::default()));
        // SAFETY: a name of the system that is there since macOS 10.9.
        let chip_key =
            unsafe { kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder };
        let encoder = CFDictionary::from_slices(&[chip_key], &[CFBoolean::new(chip)]);
        let mut session = ptr::null_mut();
        // SAFETY: the dictionary has the types that the documentation gives. The callback gets an
        // address that is valid as long as the session.
        let status = unsafe {
            VTCompressionSession::create(
                None,
                width as i32,
                height as i32,
                kCMVideoCodecType_H264,
                Some(encoder.as_opaque()),
                None,
                None,
                Some(receive),
                ptr::from_ref(&*received).cast_mut().cast(),
                NonNull::from(&mut session),
            )
        };
        check("video encoder", status)?;
        let session = NonNull::new(session).ok_or_else(|| Failed("no video encoder".into()))?;
        // SAFETY: it belongs to the caller.
        let session = unsafe { CFRetained::from_raw(session) };
        let coder = Self { session, received, width, height };
        // SAFETY: names of the system that are there since macOS 10.9 and earlier.
        unsafe {
            coder.tell(kVTCompressionPropertyKey_RealTime, CFBoolean::new(true))?;
            // Without pictures that are shown out of order, which the profile does not have either.
            coder.tell(kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false))?;
            let profile = kVTProfileLevel_H264_Baseline_AutoLevel;
            coder.tell(kVTCompressionPropertyKey_ProfileLevel, profile)?;
            // Key pictures only come when asked for.
            let never = CFNumber::new_i32(1 << 20);
            coder.tell(kVTCompressionPropertyKey_MaxKeyFrameInterval, &never)?;
        }
        coder.set_rates(bitrate, frame_rate)?;
        // SAFETY: no preconditions.
        check("video encoder", unsafe { coder.session.prepare_to_encode_frames() })?;
        Ok(coder)
    }

    fn tell(&self, name: &CFString, value: &CFType) -> Result<(), Failed> {
        // SAFETY: the callers give each setting a value of the type that it has.
        check("video encoder", unsafe { VTSessionSetProperty(&self.session, name, Some(value)) })
    }

    fn set_rates(&self, bitrate: u32, frame_rate: u32) -> Result<(), Failed> {
        // SAFETY: names of the system that are there since macOS 10.9 and earlier.
        let (average, limits, rate) = unsafe {
            (
                kVTCompressionPropertyKey_AverageBitRate,
                kVTCompressionPropertyKey_DataRateLimits,
                kVTCompressionPropertyKey_ExpectedFrameRate,
            )
        };
        self.tell(rate, &CFNumber::new_i32(frame_rate as i32))?;
        self.tell(average, &CFNumber::new_i32(bitrate as i32))?;
        // At most half as much again in any one second, in bytes.
        let most = CFNumber::new_i64(i64::from(bitrate) * 3 / 16);
        let limit = CFArray::from_retained_objects(&[most, CFNumber::new_i32(1)]);
        // The encoder on the processor does not know this one.
        let _ = self.tell(limits, limit.as_opaque());
        Ok(())
    }

    fn received(&self) -> MutexGuard<'_, Received> {
        self.received.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn picture(&self, pixels: &[u8]) -> Result<CFRetained<CVPixelBuffer>, Failed> {
        let (width, height) = (self.width as usize, self.height as usize);
        let mut made = ptr::null_mut();
        // SAFETY: on success, it is a picture that belongs to the caller. The planes are as large as
        // is checked, and nobody else has them yet.
        unsafe {
            let status = CVPixelBufferCreate(
                None,
                width,
                height,
                kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                None,
                NonNull::from(&mut made),
            );
            check("room for a picture", status)?;
            let made = NonNull::new(made).ok_or_else(|| Failed("no room for a picture".into()))?;
            let picture = CFRetained::from_raw(made);
            let flags = CVPixelBufferLockFlags(0);
            check("writing a picture", CVPixelBufferLockBaseAddress(&picture, flags))?;
            let (luma, colors) = pixels.split_at(width * height);
            let (blue, red) = colors.split_at(colors.len() / 2);
            let plane = |at: usize, lines: usize| {
                let start = CVPixelBufferGetBaseAddressOfPlane(&picture, at).cast::<u8>();
                let pitch = CVPixelBufferGetBytesPerRowOfPlane(&picture, at);
                let fits = !start.is_null()
                    && pitch >= width
                    && CVPixelBufferGetHeightOfPlane(&picture, at) >= lines;
                fits.then_some((start, pitch))
            };
            let planes = plane(0, height).zip(plane(1, height / 2));
            if let Some(((bright, bright_pitch), (color, color_pitch))) = planes {
                for (at, line) in luma.chunks_exact(width).enumerate() {
                    ptr::copy_nonoverlapping(line.as_ptr(), bright.add(at * bright_pitch), width);
                }
                let lines = blue.chunks_exact(width / 2).zip(red.chunks_exact(width / 2));
                for (at, (blue, red)) in lines.enumerate() {
                    let line = std::slice::from_raw_parts_mut(color.add(at * color_pitch), width);
                    for (pair, (blue, red)) in line.chunks_exact_mut(2).zip(blue.iter().zip(red)) {
                        (pair[0], pair[1]) = (*blue, *red);
                    }
                }
            }
            CVPixelBufferUnlockBaseAddress(&picture, flags);
            planes.map(|_| picture).ok_or_else(|| Failed("a picture without its planes".into()))
        }
    }

    /// With start codes, and with the parameter sets before key pictures.
    fn encoded(&self, sample: &CMSampleBuffer) -> Result<EncodedPicture, Failed> {
        let without = || Failed("an encoded picture without data".into());
        let mut lengths = Vec::new();
        // SAFETY: the block has as many bytes as it says, and all of them are copied.
        let pts = unsafe {
            let block = sample.data_buffer().ok_or_else(without)?;
            lengths.resize(block.data_length(), 0u8);
            let to = NonNull::from(&mut lengths[..]).cast();
            check("an encoded picture", block.copy_data_bytes(0, lengths.len(), to))?;
            sample.presentation_time_stamp().value
        };
        let key = avc::units(&lengths, 4).any(|unit| avc::kind(unit) == avc::START);
        let mut data = BytesMut::with_capacity(lengths.len() + 128);
        let mut put = |unit: &[u8]| {
            data.put_u32(1);
            data.put_slice(unit);
        };
        if key {
            // SAFETY: no preconditions.
            let format = unsafe { sample.format_description() }.ok_or_else(without)?;
            let mut count = 1;
            let mut at = 0;
            while at < count {
                let (mut start, mut size) = (ptr::null(), 0);
                // SAFETY: the set belongs to the format, which is there until the end.
                unsafe {
                    let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        &format,
                        at,
                        &mut start,
                        &mut size,
                        &mut count,
                        ptr::null_mut(),
                    );
                    check("H.264 parameters", status)?;
                    if start.is_null() {
                        return Err(without());
                    }
                    put(std::slice::from_raw_parts(start, size));
                }
                at += 1;
            }
        }
        avc::units(&lengths, 4).for_each(put);
        let (width, height) = (self.width, self.height);
        Ok(EncodedPicture { pts, key, width, height, data: data.freeze() })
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
        let picture = self.picture(pixels)?;
        let time = unsafe { CMTime::new(pts, SECOND as i32) };
        // SAFETY: the options have the types that the documentation gives. After the second call,
        // the encoder has given all it has.
        let (sent, done) = unsafe {
            let options = key.then(|| {
                let name = kVTEncodeFrameOptionKey_ForceKeyFrame;
                CFDictionary::from_slices(&[name], &[CFBoolean::new(true)])
            });
            let options = options.as_ref().map(|options| options.as_opaque());
            let none = kCMTimeInvalid;
            let (own, flags) = (ptr::null_mut(), ptr::null_mut());
            let sent = self.session.encode_frame(&picture, time, none, options, own, flags);
            (sent, self.session.complete_frames(time))
        };
        let received = std::mem::take(&mut *self.received());
        check("encoding a picture", sent)?;
        check("encoding a picture", done)?;
        check("encoding a picture", received.error)?;
        for sample in received.samples {
            out.push(self.encoded(&sample.0)?);
        }
        Ok(())
    }

    fn set(&mut self, bitrate: u32, frame_rate: u32) -> bool {
        self.set_rates(bitrate, frame_rate).is_ok()
    }
}

impl Drop for H264 {
    fn drop(&mut self) {
        // SAFETY: after these, the callback is not called any more, and `received` can go.
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}
