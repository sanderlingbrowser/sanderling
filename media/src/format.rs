//! What a file or stream contains: its tracks, their codecs, and the samples in them.

use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// Times are in microseconds.
pub type Micros = i64;

pub const SECOND: Micros = 1_000_000;

pub fn seconds(time: Micros) -> f64 {
    time as f64 / SECOND as f64
}

pub fn micros(seconds: f64) -> Micros {
    (seconds * SECOND as f64).round().clamp(-9e18, 9e18) as Micros
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum Codec {
    H264,
    Vp8,
    Vp9,
    Av1,
    Aac,
    Opus,
    /// Samples that are not compressed, as `f32`, interleaved.
    Pcm,
    Hevc,
}

impl Codec {
    /// Those that need a decoder.
    pub const COMPRESSED: [Self; 7] =
        [Self::H264, Self::Aac, Self::Vp9, Self::Opus, Self::Av1, Self::Vp8, Self::Hevc];
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Kind {
    Audio,
    Video,
}

impl Codec {
    pub fn kind(self) -> Kind {
        match self {
            Codec::H264 | Codec::Hevc | Codec::Vp8 | Codec::Vp9 | Codec::Av1 => Kind::Video,
            Codec::Aac | Codec::Opus | Codec::Pcm => Kind::Audio,
        }
    }
}

/// What a decoder has to know before the first sample.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Track {
    pub id: u32,
    pub codec: Codec,
    /// `avcC` for H.264, `hvcC` for HEVC, `AudioSpecificConfig` for AAC, `OpusHead` for Opus, `av1C` for AV1.
    pub config: Bytes,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    /// Whether its samples say how opaque each pixel is.
    pub alpha: bool,
    /// Whether it is a call: every picture is wanted at once, and none is shown out of order.
    pub live: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Sample {
    /// When it is shown.
    pub pts: Micros,
    pub duration: Micros,
    /// Whether decoding can start here.
    pub key: bool,
    pub data: Bytes,
    /// Another picture, coded in the same way, whose brightness says how opaque each pixel is.
    pub alpha: Option<Bytes>,
}

impl Sample {
    pub fn end(&self) -> Micros {
        self.pts.saturating_add(self.duration)
    }
}

#[derive(Debug, PartialEq)]
pub struct Invalid(pub &'static str);

pub type Parsed<T> = Result<T, Invalid>;

/// Reads big-endian numbers off the front of a slice.
#[derive(Clone, Copy)]
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, count: usize) -> Parsed<&'a [u8]> {
        if count > self.0.len() {
            return Err(Invalid("ends too early"));
        }
        let (taken, rest) = self.0.split_at(count);
        self.0 = rest;
        Ok(taken)
    }

    pub fn number(&mut self, bytes: usize) -> Parsed<u64> {
        Ok(self
            .take(bytes)?
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte)))
    }

    pub fn u8(&mut self) -> Parsed<u8> {
        Ok(self.number(1)? as u8)
    }

    pub fn u16(&mut self) -> Parsed<u16> {
        Ok(self.number(2)? as u16)
    }

    pub fn u32(&mut self) -> Parsed<u32> {
        Ok(self.number(4)? as u32)
    }

    pub fn u64(&mut self) -> Parsed<u64> {
        self.number(8)
    }
}
