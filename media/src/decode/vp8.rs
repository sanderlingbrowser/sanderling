//! VP8 on the processor, for systems without it and for calls everywhere.

use servo_base::generic_channel::GenericSharedMemoryPool;
use servo_media_player::video::{VideoColor, VideoMatrix};
use vp8_decoder::DecodeError;

use super::{Failed, Picture, Pixels, VideoDecoder, picture_size};
use crate::format::Sample;

pub struct Vp8 {
    decoder: vp8_decoder::Decoder,
    memory: GenericSharedMemoryPool,
}

/// A few bytes can ask for a picture of any size, and there are four of them in memory.
const MOST_PIXELS: u64 = 4096 * 2304;

impl Vp8 {
    pub fn new() -> Self {
        let mut decoder = vp8_decoder::Decoder::new();
        decoder.set_max_pixels(MOST_PIXELS);
        Self { decoder, memory: GenericSharedMemoryPool::default() }
    }
}

impl From<DecodeError> for Failed {
    fn from(error: DecodeError) -> Self {
        Failed(format!("VP8: {error}"))
    }
}

impl VideoDecoder for Vp8 {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        let Some(picture) = self.decoder.decode(&sample.data)? else {
            // It is only there for others to use.
            return Ok(());
        };
        let (width, height) = (picture.width as usize, picture.height as usize);
        let half = width.div_ceil(2);
        let size = picture_size(picture.width, picture.height);
        let pixels = self.memory.filled(size, |pixels| {
            let mut pixels = Pixels(pixels);
            for line in picture.y.chunks(picture.y_stride).take(height) {
                pixels.put(&line[..width]);
            }
            let lines =
                picture.u.chunks(picture.uv_stride).zip(picture.v.chunks(picture.uv_stride));
            for (blue, red) in lines.take(height.div_ceil(2)) {
                let pairs = pixels.next(half * 2).as_chunks_mut::<2>().0;
                for (pair, (blue, red)) in pairs.iter_mut().zip(blue.iter().zip(red)) {
                    *pair = [*blue, *red];
                }
            }
            Ok::<_, Failed>(())
        })?;
        out.push(Picture {
            pts: sample.pts,
            width: picture.width,
            height: picture.height,
            pixels,
            alpha: None,
            // It has no others: Rec. 601 in the usual range.
            color: VideoColor { matrix: VideoMatrix::Rec601, full_range: false },
        });
        Ok(())
    }

    fn finish(&mut self, _: &mut Vec<Picture>) -> Result<(), Failed> {
        Ok(())
    }

    fn flush(&mut self) {
        self.decoder.reset();
        self.memory.clear();
    }
}
