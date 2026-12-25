/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use malloc_size_of::MallocSizeOf;
use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;

/// Sanderling: how to turn brightness and colour differences into red, green and blue.
#[derive(Clone, Copy, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct VideoColor {
    pub matrix: VideoMatrix,
    /// Whether the values go from 0 to 255, and not from 16 to 235.
    pub full_range: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub enum VideoMatrix {
    Rec601,
    #[default]
    Rec709,
    Rec2020,
}

#[derive(Clone, MallocSizeOf)]
pub enum VideoFrameData {
    /// Sanderling: a plane of brightness, then a plane of colours in pairs at half the size.
    Planes(#[conditional_malloc_size_of] Arc<GenericSharedMemory>, VideoColor),
    Raw(#[conditional_malloc_size_of] Arc<Vec<u8>>),
    Texture(u32),
    OESTexture(u32),
}

pub trait Buffer: Send + Sync + MallocSizeOf {
    fn to_vec(&self) -> Option<VideoFrameData>;
}

#[derive(Clone, MallocSizeOf)]
pub struct VideoFrame {
    width: i32,
    height: i32,
    data: VideoFrameData,
    #[ignore_malloc_size_of = "Difficult"]
    _buffer: Arc<dyn Buffer>,
}

impl VideoFrame {
    pub fn new(width: i32, height: i32, buffer: Arc<dyn Buffer>) -> Option<Self> {
        let data = buffer.to_vec()?;
        Some(VideoFrame {
            width,
            height,
            data,
            _buffer: buffer,
        })
    }

    pub fn get_width(&self) -> i32 {
        self.width
    }

    pub fn get_height(&self) -> i32 {
        self.height
    }

    pub fn get_data(&self) -> Arc<Vec<u8>> {
        match self.data {
            VideoFrameData::Raw(ref data) => data.clone(),
            _ => unreachable!("invalid raw data request for texture frame"),
        }
    }

    /// Sanderling: the two planes, if it is such a frame.
    pub fn planes(&self) -> Option<(&Arc<GenericSharedMemory>, VideoColor)> {
        match &self.data {
            VideoFrameData::Planes(data, color) => Some((data, *color)),
            _ => None,
        }
    }

    /// Sanderling: the pixels as blue, green, red and how opaque they are, by
    /// which the colours are multiplied, however they came. Not for textures.
    pub fn to_bgra(&self) -> Vec<u8> {
        let Some((data, color)) = self.planes() else {
            return self.get_data().to_vec();
        };
        planes_to_bgra(self.width as usize, data, (self.width * self.height) as usize, color)
    }

    pub fn get_texture_id(&self) -> u32 {
        match self.data {
            VideoFrameData::Texture(data) | VideoFrameData::OESTexture(data) => data,
            _ => unreachable!("invalid texture id request for raw data frame"),
        }
    }

    pub fn is_gl_texture(&self) -> bool {
        matches!(
            self.data,
            VideoFrameData::Texture(_) | VideoFrameData::OESTexture(_)
        )
    }

    pub fn is_external_oes(&self) -> bool {
        matches!(self.data, VideoFrameData::OESTexture(_))
    }
}

/// Sanderling: turns the two planes of a picture with so many pixels into blue, green, red and 255.
pub fn planes_to_bgra(width: usize, data: &[u8], area: usize, color: VideoColor) -> Vec<u8> {
    // What brightness and the differences count for, in 65536ths.
    let (kr, kb) = match color.matrix {
        VideoMatrix::Rec601 => (0.299, 0.114),
        VideoMatrix::Rec709 => (0.2126, 0.0722),
        VideoMatrix::Rec2020 => (0.2627, 0.0593),
    };
    let kg = 1.0 - kr - kb;
    let (dark, light, wide) = if color.full_range {
        (0, 1.0, 1.0)
    } else {
        (16, 255.0 / 219.0, 255.0 / 224.0)
    };
    let whole = |value: f64| (value * 65536.0).round() as i32;
    let light = whole(light);
    let red = whole(2.0 * (1.0 - kr) * wide);
    let blue = whole(2.0 * (1.0 - kb) * wide);
    let green_blue = whole(2.0 * (1.0 - kb) * kb / kg * wide);
    let green_red = whole(2.0 * (1.0 - kr) * kr / kg * wide);
    let clamp = |value: i32| ((value + 32768) >> 16).clamp(0, 255) as u8;

    let (brightness, colors) = data.split_at(area);
    let stride = width.div_ceil(2) * 2;
    let mut pixels = vec![255; area * 4];
    for (y, row) in pixels.chunks_exact_mut(width * 4).enumerate() {
        let brightness = &brightness[y * width..][..width];
        let colors = &colors[y / 2 * stride..][..stride];
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let bright = (i32::from(brightness[x]) - dark) * light;
            let cb = i32::from(colors[x / 2 * 2]) - 128;
            let cr = i32::from(colors[x / 2 * 2 + 1]) - 128;
            pixel[0] = clamp(bright + blue * cb);
            pixel[1] = clamp(bright - green_blue * cb - green_red * cr);
            pixel[2] = clamp(bright + red * cr);
        }
    }
    pixels
}

pub trait VideoFrameRenderer: Send + MallocSizeOf + 'static {
    fn render(&mut self, frame: VideoFrame);
}
