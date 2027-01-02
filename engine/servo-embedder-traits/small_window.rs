/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: a film in a small window of its own that stays above the others
//! (<https://w3c.github.io/picture-in-picture/>). The page sends its pictures, in the size that the
//! window has, and the browser shows them and says what the user does with the window.

use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericCallback, GenericSharedMemory};

/// More than this on a side is no window.
const LONGEST_SIDE: u32 = 8192;

/// What a page says about one window. Each comes with the number that the page gave it.
#[derive(Deserialize, Serialize)]
pub enum SmallWindowMessage {
    Open {
        /// Of the film.
        size: (u32, u32),
        is_paused: bool,
        events: GenericCallback<SmallWindowEvent>,
    },
    Picture(SmallPicture),
    Paused(bool),
    Close,
    /// A film plays that could be in one. The browser shows a button, which asks the page to put it
    /// there or to take it back.
    Offer(GenericCallback<()>),
    Withdraw,
}

#[derive(Deserialize, Serialize)]
pub struct SmallPicture {
    pub width: u32,
    pub height: u32,
    /// The size of the film, which can change in the middle.
    pub film: (u32, u32),
    /// Red, green, blue and alpha of each pixel, without see-through ones.
    pub pixels: GenericSharedMemory,
}

impl SmallPicture {
    /// Whether it is as large as it says. Page processes are not trusted.
    pub fn is_fine(&self) -> bool {
        let is_side = |length: u32| (1..=LONGEST_SIDE).contains(&length);
        is_side(self.width) &&
            is_side(self.height) &&
            is_side(self.film.0) &&
            is_side(self.film.1) &&
            self.pixels.len() == self.width as usize * self.height as usize * 4
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum SmallWindowEvent {
    /// How large the film is in the window, in its pixels, and how large the window is for scripts.
    Resized((u32, u32), (u32, u32)),
    /// A picture is on the window, so there is time for another one.
    Shown,
    PlayOrPause,
    /// The window is gone. With `true`, the user went back to the page and wants to go on there.
    Closed(bool),
}
