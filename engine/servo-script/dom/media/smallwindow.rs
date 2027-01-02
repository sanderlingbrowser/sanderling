/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: sends the pictures of a film to its small window, see
//! `embedder_traits::small_window`. They are made as small as the window here, on the thread that the
//! player hands them out on, so that the browser has little to do with them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use embedder_traits::small_window::{SmallPicture, SmallWindowEvent, SmallWindowMessage};
use embedder_traits::{EmbedderMsg, ScriptToEmbedderChan};
use servo_base::generic_channel::{GenericCallback, GenericSharedMemoryPool};
use servo_base::id::WebViewId;
use servo_media::player::video::{VideoColor, VideoFrame, VideoMatrix};

/// How many pictures may be on their way. With more, the window would fall behind.
const MOST_ON_THEIR_WAY: u32 = 2;

pub(crate) struct SmallWindow {
    /// Differs from those of all windows of other pages, also in other processes.
    id: u64,
    webview_id: WebViewId,
    browser: Mutex<(ScriptToEmbedderChan, GenericSharedMemoryPool)>,
    /// How large pictures are to be.
    size: Mutex<(u32, u32)>,
    on_their_way: AtomicU32,
    is_paused: AtomicBool,
    is_closed: AtomicBool,
}

fn new_id() -> u64 {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    (u64::from(std::process::id()) << 32) + COUNT.fetch_add(1, Ordering::Relaxed)
}

/// As long as this is there, the browser has a button that puts the film into a small window.
pub(crate) struct FilmOffer {
    id: u64,
    webview_id: WebViewId,
    browser: ScriptToEmbedderChan,
}

impl FilmOffer {
    pub(crate) fn new(
        webview_id: WebViewId,
        browser: ScriptToEmbedderChan,
        ask: GenericCallback<()>,
    ) -> Self {
        let offer = Self {
            id: new_id(),
            webview_id,
            browser,
        };
        offer.send(SmallWindowMessage::Offer(ask));
        offer
    }

    fn send(&self, message: SmallWindowMessage) {
        let message = EmbedderMsg::SmallWindow(self.webview_id, self.id, message);
        let _ = self.browser.send(message);
    }
}

impl Drop for FilmOffer {
    fn drop(&mut self) {
        self.send(SmallWindowMessage::Withdraw);
    }
}

impl SmallWindow {
    pub(crate) fn new(webview_id: WebViewId, browser: ScriptToEmbedderChan) -> Self {
        Self {
            id: new_id(),
            webview_id,
            browser: Mutex::new((browser, GenericSharedMemoryPool::default())),
            size: Mutex::new((0, 0)),
            on_their_way: AtomicU32::new(0),
            is_paused: AtomicBool::new(false),
            is_closed: AtomicBool::new(false),
        }
    }

    fn send(&self, message: SmallWindowMessage) {
        let message = EmbedderMsg::SmallWindow(self.webview_id, self.id, message);
        let _ = self.browser.lock().unwrap().0.send(message);
    }

    pub(crate) fn open(
        &self,
        size: (u32, u32),
        is_paused: bool,
        events: GenericCallback<SmallWindowEvent>,
    ) {
        self.is_paused.store(is_paused, Ordering::Relaxed);
        self.send(SmallWindowMessage::Open { size, is_paused, events });
    }

    pub(crate) fn set_paused(&self, is_paused: bool) {
        if self.is_paused.swap(is_paused, Ordering::Relaxed) != is_paused {
            self.send(SmallWindowMessage::Paused(is_paused));
        }
    }

    pub(crate) fn close(&self) {
        if !self.is_closed.swap(true, Ordering::Relaxed) {
            self.send(SmallWindowMessage::Close);
        }
    }

    pub(crate) fn set_size(&self, size: (u32, u32)) {
        *self.size.lock().unwrap() = size;
    }

    /// The browser has shown a picture.
    pub(crate) fn picture_shown(&self) {
        let one_less = |count: u32| count.checked_sub(1);
        let _ = (self.on_their_way).try_update(Ordering::Relaxed, Ordering::Relaxed, one_less);
    }

    /// Sends a picture, unless the window has enough to do. The last one of a film that stands still
    /// has to arrive.
    pub(crate) fn show(&self, frame: &VideoFrame, is_needed: bool) {
        let size = *self.size.lock().unwrap();
        if size.0 == 0 ||
            size.1 == 0 ||
            frame.is_gl_texture() ||
            self.is_closed.load(Ordering::Relaxed) ||
            !is_needed && self.on_their_way.load(Ordering::Relaxed) >= MOST_ON_THEIR_WAY
        {
            return;
        }
        let film = (frame.get_width().max(1) as u32, frame.get_height().max(1) as u32);
        // The browser enlarges what is smaller than the window.
        let (width, height) = (size.0.min(film.0), size.1.min(film.1));
        let length = width as usize * height as usize * 4;
        let (browser, pool) = &mut *self.browser.lock().unwrap();
        let pixels = pool.filled(length, |pixels| match frame.planes() {
            Some((data, color)) => shrink_planes(data, film, color, pixels, (width, height)),
            None => shrink_pixels(&frame.get_data(), film, pixels, (width, height)),
        });
        if let Ok(pixels) = pixels {
            self.on_their_way.fetch_add(1, Ordering::Relaxed);
            let picture = SmallPicture { width, height, film, pixels };
            let message = SmallWindowMessage::Picture(picture);
            let _ = browser.send(EmbedderMsg::SmallWindow(self.webview_id, self.id, message));
        }
    }
}

/// Which pixels of a long side go into each of a short one: the first, and the one after the last.
fn parts(from: u32, to: u32) -> Vec<(usize, usize)> {
    let at = |index: u32| (u64::from(index) * u64::from(from) / u64::from(to)) as usize;
    (0..to).map(|index| (at(index), at(index + 1).max(at(index) + 1))).collect()
}

/// Brightness is the mean of all pixels that become one, color that of the middle of them.
fn shrink_planes(
    data: &[u8],
    film: (u32, u32),
    color: VideoColor,
    result: &mut [u8],
    size: (u32, u32),
) -> Result<(), ()> {
    let (width, height) = (film.0 as usize, film.1 as usize);
    let stride = width.div_ceil(2) * 2;
    let (brightness, colors) = data.split_at_checked(width * height).ok_or(())?;
    if colors.len() < stride * height.div_ceil(2) {
        return Err(());
    }
    // What brightness and the differences count for, in 65536ths.
    let (kr, kb) = match color.matrix {
        VideoMatrix::Rec601 => (0.299, 0.114),
        VideoMatrix::Rec709 => (0.2126, 0.0722),
        VideoMatrix::Rec2020 => (0.2627, 0.0593),
    };
    let kg = 1. - kr - kb;
    let (dark, light, wide) = match color.full_range {
        true => (0, 1., 1.),
        false => (16, 255. / 219., 255. / 224.),
    };
    let whole = |value: f64| (value * 65536.).round() as i32;
    let light = whole(light);
    let red = whole(2. * (1. - kr) * wide);
    let blue = whole(2. * (1. - kb) * wide);
    let green_blue = whole(2. * (1. - kb) * kb / kg * wide);
    let green_red = whole(2. * (1. - kr) * kr / kg * wide);
    let clamp = |value: i32| ((value + 32768) >> 16).clamp(0, 255) as u8;

    let columns = parts(film.0, size.0);
    let rows = parts(film.1, size.1);
    let mut sums = vec![0u32; size.0 as usize];
    for (row, (top, bottom)) in result.chunks_exact_mut(size.0 as usize * 4).zip(rows) {
        sums.fill(0);
        for line in brightness[top * width..bottom * width].chunks_exact(width) {
            for (sum, (left, right)) in sums.iter_mut().zip(&columns) {
                *sum += line[*left..*right].iter().map(|value| u32::from(*value)).sum::<u32>();
            }
        }
        let colors = &colors[(top + bottom) / 2 / 2 * stride..][..stride];
        for ((pixel, sum), (left, right)) in row.chunks_exact_mut(4).zip(&sums).zip(&columns) {
            let count = ((right - left) * (bottom - top)) as u32;
            let gray = (((sum + count / 2) / count) as i32 - dark) * light;
            let pair = (left + right) / 2 / 2 * 2;
            let (cb, cr) = (i32::from(colors[pair]) - 128, i32::from(colors[pair + 1]) - 128);
            pixel[0] = clamp(gray + cr * red);
            pixel[1] = clamp(gray - cb * green_blue - cr * green_red);
            pixel[2] = clamp(gray + cb * blue);
            pixel[3] = 255;
        }
    }
    Ok(())
}

/// For films that are see-through in places, which are on black here. Their pixels are BGRA.
fn shrink_pixels(
    data: &[u8],
    film: (u32, u32),
    result: &mut [u8],
    size: (u32, u32),
) -> Result<(), ()> {
    let width = film.0 as usize;
    if data.len() < width * film.1 as usize * 4 {
        return Err(());
    }
    let columns = parts(film.0, size.0);
    let rows = parts(film.1, size.1);
    for (row, (top, bottom)) in result.chunks_exact_mut(size.0 as usize * 4).zip(rows) {
        let line = &data[(top + bottom) / 2 * width * 4..][..width * 4];
        for (pixel, (left, right)) in row.chunks_exact_mut(4).zip(&columns) {
            let from = &line[(left + right) / 2 * 4..][..4];
            let opacity = u32::from(from[3]);
            let on_black = |value: u8| (u32::from(value) * opacity / 255) as u8;
            pixel.copy_from_slice(&[on_black(from[2]), on_black(from[1]), on_black(from[0]), 255]);
        }
    }
    Ok(())
}
