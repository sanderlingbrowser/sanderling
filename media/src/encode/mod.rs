//! Encoders for calls: every picture and every 20 ms of sound come out at once, and nothing waits
//! for what follows. VP8 and Opus are our own on every system. H.264 is only there if the system
//! has it.

#[cfg(target_os = "macos")]
mod apple;
#[cfg(not(any(windows, target_os = "macos")))]
mod ffmpeg;
#[cfg(windows)]
mod media_foundation;
mod picture;
#[cfg(test)]
mod tests;
mod vp8;

use std::sync::OnceLock;

#[cfg(target_os = "macos")]
use apple as system;
use bytes::Bytes;
#[cfg(not(any(windows, target_os = "macos")))]
use ffmpeg as system;
#[cfg(windows)]
use media_foundation as system;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;

use crate::decode::Failed;
use crate::format::{Codec, Micros};
use crate::remote;

/// How the pixels of a picture to encode are laid out, without gaps. In the first two, colours are
/// at half the size, rounded up, in the usual range for video (16 to 235).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Layout {
    /// A plane of brightness, then one of colours in pairs.
    Nv12,
    /// Three planes.
    I420,
    /// Four bytes for each pixel, of which the last does not matter.
    Bgra,
}

impl Layout {
    /// How many bytes such a picture has.
    pub fn size(self, width: u32, height: u32) -> usize {
        match self {
            Layout::Nv12 | Layout::I420 => crate::decode::picture_size(width, height),
            Layout::Bgra => width as usize * height as usize * 4,
        }
    }
}

/// A picture to encode.
#[derive(Clone, Deserialize, Serialize)]
pub struct RawPicture {
    pub pts: Micros,
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    pub pixels: GenericSharedMemory,
}

/// These can change at any time, and only another codec or scale needs a new key picture.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct VideoSettings {
    /// H.264 or VP8.
    pub codec: Codec,
    /// Bits for each second.
    pub bitrate: u32,
    /// How many pictures come in each second, about.
    pub frame_rate: u32,
    /// Each side is divided by this. Less than 1 counts as 1.
    pub scale_down: f64,
    /// Without the graphics card, for example because it failed.
    pub by_processor: bool,
}

/// A picture as calls send it: for VP8 one frame, for H.264 units with start codes, and with the
/// parameter sets before each key picture.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EncodedPicture {
    pub pts: Micros,
    pub key: bool,
    pub width: u32,
    pub height: u32,
    pub data: Bytes,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct AudioSettings {
    /// 1 or 2.
    pub channels: u32,
    /// Bits for each second, from 6000 to 510000.
    pub bitrate: u32,
    /// Rather speech than music.
    pub speech: bool,
    /// Repeats a little of each packet in the next one, for packets that are lost.
    pub fec: bool,
    /// How many of 100 packets are lost, about. Without any, `fec` does nothing.
    pub loss: u32,
    /// Sends nothing while it is silent.
    pub dtx: bool,
}

/// How many samples for each channel a packet of sound has: 20 ms at 48 kHz.
pub const PACKET: usize = 960;

pub trait VideoEncoder {
    /// Adds what comes out to `out`: one picture, or none if there is no room for it in the bit
    /// rate. The first one is always a key picture, and so is one of another size.
    fn encode(
        &mut self,
        picture: &RawPicture,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), Failed>;
    fn set(&mut self, settings: &VideoSettings) -> Result<(), Failed>;
}

pub trait AudioEncoder {
    /// Takes [`PACKET`] samples for each channel, interleaved. None if there is nothing to send.
    fn encode(&mut self, samples: &[f32]) -> Result<Option<Bytes>, Failed>;
    fn set(&mut self, settings: &AudioSettings) -> Result<(), Failed>;
}

pub fn video_encoder(settings: &VideoSettings) -> Result<Box<dyn VideoEncoder>, Failed> {
    match remote::host() {
        Some(host) => host.video_encoder(settings),
        None => video_here(settings),
    }
}

pub fn audio_encoder(settings: &AudioSettings) -> Result<Box<dyn AudioEncoder>, Failed> {
    match remote::host() {
        Some(host) => host.audio_encoder(settings),
        None => audio_here(settings),
    }
}

/// Whether there is an encoder for this. The answer is kept.
pub fn can_encode(codec: Codec) -> bool {
    static H264: OnceLock<bool> = OnceLock::new();
    match codec {
        Codec::Vp8 | Codec::Opus => true,
        Codec::H264 => *H264.get_or_init(|| match remote::host() {
            Some(host) => host.can_encode(codec),
            None => can_encode_here(codec),
        }),
        _ => false,
    }
}

pub fn can_encode_here(codec: Codec) -> bool {
    match codec {
        Codec::Vp8 | Codec::Opus => true,
        Codec::H264 => system::supported(),
        _ => false,
    }
}

/// Loads what the encoders are made of, see [`crate::decode::prepare`].
pub fn prepare() {
    #[cfg(not(any(windows, target_os = "macos")))]
    system::supported();
}

pub fn video_here(settings: &VideoSettings) -> Result<Box<dyn VideoEncoder>, Failed> {
    Ok(Box::new(Encoder::new(settings)?))
}

pub fn audio_here(settings: &AudioSettings) -> Result<Box<dyn AudioEncoder>, Failed> {
    Ok(Box::new(crate::opus::Encoder::new(settings)?))
}

/// The largest side and the most pixels of a picture that comes in, and the most that go out. Most
/// decoders for H.264 end there, and so do the numbers in the packets.
const MOST_SIDE: u32 = 16_383;
const MOST_PIXELS: u64 = 8192 * 4352;
const MOST_ENCODED: u64 = 4096 * 2304;

/// What makes one codec, for pictures of one size.
trait Coder {
    /// `pixels` are in [`Layout::I420`].
    fn encode(
        &mut self,
        pixels: &[u8],
        pts: Micros,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), Failed>;
    /// False if that takes a new one.
    fn set(&mut self, bitrate: u32, frame_rate: u32) -> bool;
}

/// Brings pictures into the size and layout that a [`Coder`] needs, and replaces it when that
/// changes.
struct Encoder {
    settings: VideoSettings,
    coder: Option<(u32, u32, Box<dyn Coder>)>,
    /// The picture in I420, and then in its new size.
    pixels: Vec<u8>,
    scaled: Vec<u8>,
}

impl Encoder {
    fn new(settings: &VideoSettings) -> Result<Self, Failed> {
        let settings = checked(settings)?;
        if !can_encode_here(settings.codec) {
            return Err(Failed(format!("no encoder for {:?}", settings.codec)));
        }
        Ok(Self { settings, coder: None, pixels: Vec::new(), scaled: Vec::new() })
    }

    fn coder(&self, width: u32, height: u32) -> Result<Box<dyn Coder>, Failed> {
        let settings = &self.settings;
        match settings.codec {
            Codec::Vp8 => {
                Ok(Box::new(vp8::Vp8::new(width, height, settings.bitrate, settings.frame_rate)?))
            },
            _ => system::h264(
                width,
                height,
                settings.bitrate,
                settings.frame_rate,
                settings.by_processor,
            ),
        }
    }
}

fn checked(settings: &VideoSettings) -> Result<VideoSettings, Failed> {
    if !settings.scale_down.is_finite() {
        return Err(Failed("a scale that is no number".into()));
    }
    Ok(VideoSettings {
        bitrate: settings.bitrate.clamp(10_000, 50_000_000),
        frame_rate: settings.frame_rate.clamp(1, 120),
        scale_down: settings.scale_down.clamp(1.0, 1000.0),
        ..*settings
    })
}

/// The size in which a picture is encoded.
fn encoded_size(width: u32, height: u32, settings: &VideoSettings) -> (u32, u32) {
    let pixels = u64::from(width) * u64::from(height);
    let fit = (pixels as f64 / MOST_ENCODED as f64).sqrt().max(1.0);
    let scale = settings.scale_down.max(fit);
    let side = |length: u32| {
        let length = (f64::from(length) / scale) as u32;
        match settings.codec {
            // Colours are at half the size, and some encoders take nothing smaller.
            Codec::H264 => (length & !1).max(32),
            _ => length.max(1),
        }
    };
    (side(width), side(height))
}

impl VideoEncoder for Encoder {
    fn encode(
        &mut self,
        picture: &RawPicture,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), Failed> {
        let (width, height) = (picture.width, picture.height);
        // Encoders calculate with the time, some in other units.
        let limit = i64::MAX / 1000;
        if !(1..=MOST_SIDE).contains(&width)
            || !(1..=MOST_SIDE).contains(&height)
            || u64::from(width) * u64::from(height) > MOST_PIXELS
            || picture.pixels.len() != picture.layout.size(width, height)
            || !(-limit..limit).contains(&picture.pts)
        {
            return Err(Failed("not a picture that can be encoded".into()));
        }
        let (new_width, new_height) = encoded_size(width, height, &self.settings);
        picture::to_i420(picture, &mut self.pixels);
        let pixels = if (new_width, new_height) == (width, height) {
            &self.pixels
        } else {
            let from = vp8_decoder::Picture::from_i420(&self.pixels, width, height)
                .ok_or_else(|| Failed("a picture without all its parts".into()))?;
            self.scaled.clear();
            vp8_encoder::scale_i420(&from, new_width, new_height, &mut self.scaled);
            &self.scaled
        };
        let fits =
            |(width, height, _): &(u32, u32, _)| (*width, *height) == (new_width, new_height);
        if !self.coder.as_ref().is_some_and(fits) {
            // The old one goes first, to have the memory of only one at a time.
            self.coder = None;
            self.coder = Some((new_width, new_height, self.coder(new_width, new_height)?));
        }
        let (.., coder) = self.coder.as_mut().unwrap();
        let before = out.len();
        let Err(error) = coder.encode(pixels, picture.pts, key, out) else {
            return Ok(());
        };
        out.truncate(before);
        self.coder = None;
        if self.settings.codec != Codec::H264 || self.settings.by_processor {
            return Err(error);
        }
        // Graphics cards go away, or have too much to do. The processor is always there.
        log::warn!("Encoding goes on without the graphics card: {}", error.0);
        self.settings.by_processor = true;
        let mut coder = self.coder(new_width, new_height)?;
        coder.encode(pixels, picture.pts, true, out)?;
        self.coder = Some((new_width, new_height, coder));
        Ok(())
    }

    fn set(&mut self, settings: &VideoSettings) -> Result<(), Failed> {
        let mut settings = checked(settings)?;
        if settings.codec != self.settings.codec {
            if !can_encode_here(settings.codec) {
                return Err(Failed(format!("no encoder for {:?}", settings.codec)));
            }
            self.coder = None;
        }
        // What has failed once would only fail again.
        settings.by_processor |= self.settings.by_processor;
        let same = (settings.bitrate, settings.frame_rate)
            == (self.settings.bitrate, self.settings.frame_rate);
        if !same
            && let Some((.., coder)) = &mut self.coder
            && !coder.set(settings.bitrate, settings.frame_rate)
        {
            self.coder = None;
        }
        self.settings = settings;
        Ok(())
    }
}
