/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: pages that want to use cameras, microphones and screens. The browser
//! process asks the user, opens the device, and sends on what comes from it. A page process never
//! has a device itself.

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericReceiver, GenericSender, GenericSharedMemory};

/// What a page would like of one property, as in `ConstrainULongRange`.
#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct Constraint<T> {
    pub min: Option<T>,
    pub max: Option<T>,
    pub exact: Option<T>,
    pub ideal: Option<T>,
}

#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct DeviceWish {
    /// One of these, or the page gets nothing.
    pub exact: Vec<String>,
    pub ideal: Vec<String>,
    pub exact_group: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct VideoWish {
    pub device: DeviceWish,
    pub width: Constraint<u32>,
    pub height: Constraint<u32>,
    pub aspect_ratio: Constraint<f64>,
    pub frame_rate: Constraint<f64>,
    /// "user" or "environment", which computers do not tell apart.
    pub facing: Constraint<String>,
    /// "monitor", "window" or "browser".
    pub surface: Constraint<String>,
}

#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct AudioWish {
    pub device: DeviceWish,
    pub echo_cancellation: Constraint<bool>,
    pub noise_suppression: Constraint<bool>,
    pub auto_gain: Constraint<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum CaptureWish {
    /// `getUserMedia()`. At least one of them is there.
    Devices {
        audio: Option<AudioWish>,
        video: Option<VideoWish>,
    },
    /// `getDisplayMedia()`
    Screen(VideoWish),
}

/// Why a page gets nothing.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum CaptureError {
    NotAllowed,
    NotFound,
    /// The device is there but does not work, or another program has it.
    NotReadable,
    /// The name of the constraint that nothing fulfils.
    Overconstrained(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum CaptureKind {
    Camera,
    Microphone,
    Speaker,
    Screen,
}

/// For `enumerateDevices()`. The ids are made for the site, and the other names are empty as long
/// as the user has not allowed it to use a device of this kind.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CaptureDevice {
    pub kind: CaptureKind,
    pub id: String,
    pub label: String,
    pub group: String,
}

/// What a track is, for `getSettings()`.
#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct CaptureSettings {
    pub label: String,
    pub device: String,
    pub group: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    pub channels: u32,
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    /// "monitor" or "window", for screens.
    pub surface: Option<String>,
}

/// Something that the page got.
#[derive(Debug, Deserialize, Serialize)]
pub struct CapturedTrack {
    pub kind: CaptureKind,
    pub settings: CaptureSettings,
    pub media: GenericReceiver<Captured>,
    /// The device is closed when this goes.
    pub control: GenericSender<CaptureControl>,
}

/// Times are in microseconds since the device was opened.
#[derive(Debug, Deserialize, Serialize)]
pub enum Captured {
    /// A plane of brightness, then one of colours at half the size, in pairs.
    Picture {
        time: i64,
        width: u32,
        height: u32,
        pixels: GenericSharedMemory,
    },
    /// At 48 kHz.
    Sound { time: i64, samples: Vec<[f32; 2]> },
}

#[derive(Debug, Deserialize, Serialize)]
pub enum CaptureControl {
    /// The page has dealt with one more picture. It only gets a few before it says so.
    Took,
}
