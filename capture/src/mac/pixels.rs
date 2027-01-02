//! Reading the pictures of the system.

use objc2_core_foundation::CGRect;
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::*;

use crate::mode::LARGEST;
use crate::picture::{bgra, nv12};
use crate::{Layout, Picture, now};

/// `420v`: brightness, then blue and red in turns, from 16 to 235.
pub const NV12: u32 = u32::from_be_bytes(*b"420v");
pub const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// Copies a picture, or a part of it, given in pixels. None if there is none in there, which is so
/// for a screen where nothing has changed.
pub fn read(sample: &CMSampleBuffer, part: Option<CGRect>) -> Option<Picture> {
    let time = now();
    // SAFETY: the buffer is locked while its memory is read, which is as large as it says.
    unsafe {
        let buffer = sample.image_buffer()?;
        let only_read = CVPixelBufferLockFlags::ReadOnly;
        if CVPixelBufferLockBaseAddress(&buffer, only_read) != kCVReturnSuccess {
            return None;
        }
        let picture = copy(&buffer, part);
        CVPixelBufferUnlockBaseAddress(&buffer, only_read);
        let (width, height, layout, data) = picture?;
        Some(Picture {
            width,
            height,
            layout,
            data,
            time,
        })
    }
}

/// Safety: the buffer must be locked.
unsafe fn copy(
    buffer: &CVPixelBuffer,
    part: Option<CGRect>,
) -> Option<(u32, u32, Layout, Vec<u8>)> {
    let (width, height) = (
        CVPixelBufferGetWidth(buffer),
        CVPixelBufferGetHeight(buffer),
    );
    let sizes = 1..=LARGEST as usize;
    if !sizes.contains(&width) || !sizes.contains(&height) {
        return None;
    }
    // SAFETY: see above. Each plane has as many rows, and the last may have no gap after it.
    let plane = |start: *mut std::ffi::c_void, stride: usize, row: usize, rows: usize| unsafe {
        let is_there = !start.is_null() && stride >= row;
        let length = stride * (rows - 1) + row;
        is_there.then(|| std::slice::from_raw_parts(start.cast::<u8>(), length))
    };
    match CVPixelBufferGetPixelFormatType(buffer) {
        NV12 if CVPixelBufferGetHeightOfPlane(buffer, 1) >= height.div_ceil(2) => {
            let [bright, colors] = [
                (0, width, height),
                (1, width.div_ceil(2) * 2, height.div_ceil(2)),
            ]
            .map(|(at, row, rows)| {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, at);
                let start = CVPixelBufferGetBaseAddressOfPlane(buffer, at);
                plane(start, stride, row, rows).map(|bytes| (bytes, stride))
            });
            let (width, height) = (width as u32, height as u32);
            Some((
                width,
                height,
                Layout::Nv12,
                nv12(bright?, colors?, width, height)?,
            ))
        }
        BGRA => {
            let stride = CVPixelBufferGetBytesPerRow(buffer);
            let bytes = plane(
                CVPixelBufferGetBaseAddress(buffer),
                stride,
                width * 4,
                height,
            )?;
            let (x, y, width, height) = within(part, width as u32, height as u32)?;
            let start = y as usize * stride + x as usize * 4;
            let data = bgra(bytes.get(start..)?, stride, width, height, false)?;
            Some((width, height, Layout::Bgra, data))
        }
        _ => None,
    }
}

/// The part that is asked for as whole pixels, or all.
fn within(part: Option<CGRect>, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let Some(part) = part else {
        return Some((0, 0, width, height));
    };
    // Numbers that are no numbers become 0, and those that are too large the largest.
    let (x, y) = (part.origin.x.round() as u32, part.origin.y.round() as u32);
    let across = (part.size.width.round() as u32).min(width.checked_sub(x)?);
    let down = (part.size.height.round() as u32).min(height.checked_sub(y)?);
    if across == 0 || down == 0 {
        return Some((0, 0, width, height));
    }
    Some((x, y, across, down))
}
