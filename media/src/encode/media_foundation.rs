//! Encodes H.264 with Media Foundation: with the graphics card if it can, else with the encoder
//! that comes with Windows.

use std::collections::VecDeque;
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, Result};

use super::{Coder, EncodedPicture};
use crate::decode::media_foundation::{Functions, Output, TICKS, Transform, functions, pair};
use crate::decode::{Failed, avc, live, use_com};
use crate::format::{Micros, SECOND};

pub fn supported() -> bool {
    use_com();
    functions().is_some_and(|functions| {
        encoders(functions, true).into_iter().chain(encoders(functions, false)).next().is_some()
    })
}

fn encoders(functions: &Functions, by_processor: bool) -> Vec<IMFActivate> {
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let kind = if by_processor { MFT_ENUM_FLAG_SYNCMFT } else { MFT_ENUM_FLAG_HARDWARE };
    let flags = kind | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut list = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: the list has `count` entries and has to be freed, and so have they.
    unsafe {
        let result = (functions.enumerate)(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags.0 as u32,
            std::ptr::null(),
            &output,
            &mut list,
            &mut count,
        );
        if result.is_err() || list.is_null() {
            return Vec::new();
        }
        let found = (0..count as usize).filter_map(|at| list.add(at).read()).collect();
        CoTaskMemFree(Some(list.cast()));
        found
    }
}

pub fn h264(
    width: u32,
    height: u32,
    bitrate: u32,
    frame_rate: u32,
    by_processor: bool,
) -> std::result::Result<Box<dyn Coder>, Failed> {
    use_com();
    let functions = functions().ok_or_else(|| Failed("no Media Foundation".into()))?;
    let mut error = Failed("no encoder for H.264".into());
    // The graphics card first, if it is not left out.
    for slow in [false, true].into_iter().skip(usize::from(by_processor)) {
        for activate in encoders(functions, slow) {
            match H264::new(functions, &activate, width, height, bitrate, frame_rate) {
                Ok(coder) => return Ok(Box::new(coder)),
                Err(failed) => error = failed.into(),
            }
        }
    }
    Err(error)
}

struct H264 {
    transform: Transform,
    settings: Option<ICodecAPI>,
    /// Encoders on graphics cards work beside the program, and say what they want.
    events: Option<IMFMediaEventGenerator>,
    /// How many pictures it wants, and how many it has ready.
    wanted: u32,
    ready: u32,
    /// The times of the pictures that are in it.
    waiting: VecDeque<Micros>,
    width: u32,
    height: u32,
    frame_rate: u32,
    nv12: Vec<u8>,
}

/// How long a picture can take. Longer than that is of no use in a call.
const PATIENCE: Duration = Duration::from_millis(250);
/// How many pictures can be in the encoder without one coming out.
const MOST_WAITING: usize = 8;

impl H264 {
    fn new(
        functions: &'static Functions,
        activate: &IMFActivate,
        width: u32,
        height: u32,
        bitrate: u32,
        frame_rate: u32,
    ) -> Result<Self> {
        // SAFETY: the attributes have the types that the documentation gives.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let mut events = None;
            if let Ok(attributes) = transform.GetAttributes() {
                if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    events = Some(transform.cast()?);
                }
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let mut coder = Self {
                settings: transform.cast().ok(),
                transform: Transform { functions, transform, provides: false, size: 0 },
                events,
                wanted: 0,
                ready: 0,
                waiting: VecDeque::new(),
                width,
                height,
                frame_rate,
                nv12: Vec::new(),
            };
            // Not every encoder knows all of these.
            coder.tell(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_CBR.0 as u32,
            );
            coder.tell(&CODECAPI_AVEncCommonMeanBitRate, bitrate);
            coder.tell(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            // Key pictures only come when asked for.
            coder.tell(&CODECAPI_AVEncMPVGOPSize, u32::MAX);
            if let Some(settings) = &coder.settings {
                let _ = settings.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }

            let transform = &coder.transform.transform;
            let output = functions.media_type()?;
            coder.describe(&output, MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_ConstrainedBase.0 as u32)?;
            if transform.SetOutputType(0, &output, 0).is_err() {
                // Older ones only know this name for it.
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
                transform.SetOutputType(0, &output, 0)?;
            }
            let input = functions.media_type()?;
            coder.describe(&input, MFVideoFormat_NV12)?;
            transform.SetInputType(0, &input, 0)?;
            coder.transform.start()?;
            Ok(coder)
        }
    }

    unsafe fn describe(&self, kind: &IMFMediaType, format: GUID) -> Result<()> {
        // SAFETY: the attributes have the types that the documentation gives.
        unsafe {
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &format)?;
            kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(self.width, self.height))?;
            kind.SetUINT64(&MF_MT_FRAME_RATE, pair(self.frame_rate, 1))?;
            kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // As the pictures are converted.
            kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
            kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
        }
    }

    fn tell(&self, setting: &GUID, value: u32) -> bool {
        let Some(settings) = &self.settings else {
            return false;
        };
        // SAFETY: these settings are numbers of this size.
        unsafe { settings.SetValue(setting, &VARIANT::from(value)) }.is_ok()
    }

    /// Takes what the encoder has said, and waits until there is some of what is counted.
    fn listen(&mut self, wanted: impl Fn(&Self) -> bool) -> Result<bool> {
        let start = Instant::now();
        while let Some(events) = &self.events {
            // SAFETY: no preconditions.
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    // SAFETY: no preconditions, in both.
                    let (kind, status) = unsafe { (event.GetType()?, event.GetStatus()?) };
                    status.ok()?;
                    if kind == METransformNeedInput.0 as u32 {
                        self.wanted += 1;
                    } else if kind == METransformHaveOutput.0 as u32 {
                        self.ready += 1;
                    }
                },
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if wanted(self) {
                        return Ok(true);
                    }
                    if start.elapsed() > PATIENCE {
                        return Ok(false);
                    }
                    // There is no way to wait for a limited time.
                    thread::sleep(Duration::from_millis(1));
                },
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    fn send(&mut self, pixels: &[u8], pts: Micros) -> Result<()> {
        let (luma, colors) = pixels.split_at((self.width * self.height) as usize);
        let (blue, red) = colors.split_at(colors.len() / 2);
        self.nv12.clear();
        self.nv12.extend_from_slice(luma);
        self.nv12.extend(blue.iter().zip(red).flat_map(|(blue, red)| [*blue, *red]));
        let duration = SECOND / i64::from(self.frame_rate);
        let input = self.transform.functions.input(&self.nv12, pts, duration)?;
        if !self.listen(|coder| coder.wanted > 0)? || !self.transform.send(&input)? {
            return Err(E_FAIL.into());
        }
        self.wanted = self.wanted.saturating_sub(1);
        self.waiting.push_back(pts);
        Ok(())
    }

    fn receive(&mut self, out: &mut Vec<EncodedPicture>) -> Result<()> {
        self.listen(|coder| coder.ready > 0)?;
        loop {
            if self.events.is_some() {
                if self.ready == 0 {
                    return Ok(());
                }
                self.ready -= 1;
            }
            match self.transform.receive()? {
                Output::Sample(sample) => {
                    let data = self.data(&sample)?;
                    if data.is_empty() {
                        continue;
                    }
                    // SAFETY: no preconditions.
                    let time = unsafe { sample.GetSampleTime() }.map(|time| time / TICKS);
                    let pts = live::time_of(&mut self.waiting, time.unwrap_or_default());
                    let key = live::start_codes(&data).any(|unit| avc::kind(unit) == avc::START);
                    let (width, height) = (self.width, self.height);
                    out.push(EncodedPicture { pts, key, width, height, data });
                },
                Output::NewFormat => {
                    // SAFETY: it is one that the encoder offers.
                    unsafe {
                        let transform = &self.transform.transform;
                        let kind = transform.GetOutputAvailableType(0, 0)?;
                        transform.SetOutputType(0, &kind, 0)?;
                    }
                    self.transform.look_at_output()?;
                    // It then says once more that there is something.
                    self.listen(|coder| coder.ready > 0)?;
                },
                Output::Nothing => return Ok(()),
            }
        }
    }

    /// With the parameter sets before key pictures.
    fn data(&self, sample: &IMFSample) -> Result<Bytes> {
        // SAFETY: the buffer has as many bytes as it says while it is locked.
        let data = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut length) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let data = if start.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(start, length as usize).to_vec()
            };
            buffer.Unlock()?;
            data
        };
        let has = |kind| live::start_codes(&data).any(|unit| avc::kind(unit) == kind);
        if !has(avc::START) || has(avc::SEQUENCE) {
            return Ok(data.into());
        }
        // SAFETY: only reads an attribute of the size that it has.
        let mut whole = unsafe {
            let kind = self.transform.transform.GetOutputCurrentType(0)?;
            let mut sets = vec![0; kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
            kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut sets, None)?;
            sets
        };
        whole.extend_from_slice(&data);
        Ok(whole.into())
    }
}

impl Coder for H264 {
    fn encode(
        &mut self,
        pixels: &[u8],
        pts: Micros,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> std::result::Result<(), Failed> {
        if key {
            self.tell(&CODECAPI_AVEncVideoForceKeyFrame, 1);
        }
        self.send(pixels, pts)?;
        self.receive(out)?;
        if self.waiting.len() > MOST_WAITING {
            return Err(Failed("the encoder keeps the pictures".into()));
        }
        Ok(())
    }

    fn set(&mut self, bitrate: u32, frame_rate: u32) -> bool {
        // It plans with the rate that it started with, and what counts is the room for each picture.
        let bitrate = u64::from(bitrate) * u64::from(self.frame_rate) / u64::from(frame_rate);
        self.tell(&CODECAPI_AVEncCommonMeanBitRate, bitrate.min(u32::MAX.into()) as u32)
    }
}

impl Drop for H264 {
    fn drop(&mut self) {
        // Those on graphics cards have threads that only end with this.
        if let Ok(shutdown) = self.transform.transform.cast::<IMFShutdown>() {
            // SAFETY: no preconditions. It is not used afterwards but for a last message, which it
            // may refuse.
            let _ = unsafe { shutdown.Shutdown() };
        }
    }
}
