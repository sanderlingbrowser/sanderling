//! Pictures of screens and windows as Windows has always made them. They are for previews, and
//! for versions that have nothing better.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsHungAppWindow, PW_RENDERFULLCONTENT,
};

use crate::Wish;
use crate::mode::LARGEST;
use crate::picture::bgra;
use crate::unpack::shrink;

/// A picture in memory that Windows can draw on.
struct Canvas {
    context: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    pixels: *mut c_void,
    width: u32,
    height: u32,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Option<Self> {
        if !(1..=LARGEST).contains(&width) || !(1..=LARGEST).contains(&height) {
            return None;
        }
        let about = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative: the first row is at the top.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: what is made is checked, and `drop` gives it back.
        unsafe {
            let context = CreateCompatibleDC(None);
            if context.is_invalid() {
                return None;
            }
            let mut pixels = null_mut();
            let bitmap = CreateDIBSection(None, &about, DIB_RGB_COLORS, &mut pixels, None, 0);
            let Some(bitmap) = bitmap.ok().filter(|_| !pixels.is_null()) else {
                let _ = DeleteDC(context);
                return None;
            };
            Some(Self {
                context,
                bitmap,
                before: SelectObject(context, bitmap.into()),
                pixels,
                width,
                height,
            })
        }
    }

    fn data(&self) -> Option<Vec<u8>> {
        let row = self.width as usize * 4;
        // SAFETY: the picture has as many bytes, and Windows has finished drawing after this.
        let bytes = unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.pixels.cast::<u8>(), row * self.height as usize)
        };
        bgra(bytes, row, self.width, self.height, false)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: all three are ours. A bitmap that is in use cannot be deleted.
        unsafe {
            SelectObject(self.context, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.context);
        }
    }
}

type Drawn = (Vec<u8>, u32, u32);

fn size(place: &RECT) -> Option<(u32, u32)> {
    let across = u32::try_from(place.right.checked_sub(place.left)?).ok()?;
    let down = u32::try_from(place.bottom.checked_sub(place.top)?).ok()?;
    (across > 0 && down > 0).then_some((across, down))
}

/// A part of the desktop, as large as `wish` allows.
pub fn screen(place: &RECT, wish: Wish) -> Option<Drawn> {
    let (across, down) = size(place)?;
    let (width, height) = wish.fit(across, down);
    let canvas = Canvas::new(width, height)?;
    // SAFETY: the desktop's context is given back.
    let is_drawn = unsafe {
        let desktop = GetDC(None);
        SetStretchBltMode(canvas.context, HALFTONE);
        let (from, to) = (Some(desktop), canvas.context);
        let result = StretchBlt(
            to,
            0,
            0,
            width as i32,
            height as i32,
            from,
            place.left,
            place.top,
            across as i32,
            down as i32,
            SRCCOPY,
        );
        ReleaseDC(None, desktop);
        result.as_bool()
    };
    is_drawn
        .then(|| canvas.data())?
        .map(|data| (data, width, height))
}

/// A window, also where others cover it. The program that it belongs to draws it, so one that
/// hangs is left out.
pub fn window(window: HWND, wish: Wish) -> Option<Drawn> {
    let mut place = RECT::default();
    // SAFETY: Windows checks whether there is such a window, here and below.
    unsafe {
        if IsHungAppWindow(window).as_bool() {
            return None;
        }
        GetWindowRect(window, &mut place).ok()?;
    }
    let (width, height) = size(&place)?;
    let canvas = Canvas::new(width, height)?;
    let flags = PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT);
    if !unsafe { PrintWindow(window, canvas.context, flags) }.as_bool() {
        return None;
    }
    let to = wish.fit(width, height);
    Some((shrink(canvas.data()?, (width, height), to), to.0, to.1))
}
