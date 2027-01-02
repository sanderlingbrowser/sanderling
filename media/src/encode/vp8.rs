//! VP8 on the processor, the same on every system.

use vp8_encoder::{EncodeError, EncoderConfig, Picture};

use super::{Coder, EncodedPicture};
use crate::decode::Failed;
use crate::format::{Micros, SECOND};

pub struct Vp8 {
    encoder: vp8_encoder::Encoder,
    width: u32,
    height: u32,
    bitrate: u32,
    /// How many bits were sent that there was no room for yet.
    debt: f64,
    last: Option<Micros>,
}

/// For how many seconds bits can be sent in advance. More would wait on the way, and be late.
const MOST_DEBT: f64 = 0.5;

impl From<EncodeError> for Failed {
    fn from(error: EncodeError) -> Self {
        Failed(error.to_string())
    }
}

impl Vp8 {
    pub fn new(width: u32, height: u32, bitrate: u32, frame_rate: u32) -> Result<Self, Failed> {
        let config = EncoderConfig::new(width, height, frame_rate, bitrate);
        let encoder = vp8_encoder::Encoder::new(config)?;
        Ok(Self { encoder, width, height, bitrate, debt: 0.0, last: None })
    }
}

impl Coder for Vp8 {
    fn encode(
        &mut self,
        pixels: &[u8],
        pts: Micros,
        key: bool,
        out: &mut Vec<EncodedPicture>,
    ) -> Result<(), Failed> {
        let since = self.last.map_or(0, |last| pts.saturating_sub(last)).clamp(0, SECOND);
        self.last = Some(pts);
        let bitrate = f64::from(self.bitrate);
        let paid = bitrate * since as f64 / SECOND as f64;
        self.debt = (self.debt - paid).clamp(0.0, 2.0 * MOST_DEBT * bitrate);
        // The encoder leaves pictures out as well, but goes by the highest rate it ever had. That
        // is too late after the network got worse.
        if !key && self.debt > MOST_DEBT * bitrate {
            return Ok(());
        }
        let picture = Picture::from_i420(pixels, self.width, self.height)
            .ok_or(EncodeError::InvalidPicture)?;
        if let Some(frame) = self.encoder.encode(&picture, key)? {
            self.debt += frame.data.len() as f64 * 8.0;
            out.push(EncodedPicture {
                pts,
                key: frame.keyframe,
                width: self.width,
                height: self.height,
                data: frame.data.into(),
            });
        }
        Ok(())
    }

    fn set(&mut self, bitrate: u32, frame_rate: u32) -> bool {
        self.bitrate = bitrate;
        self.encoder.set_rates(bitrate, frame_rate);
        true
    }
}
