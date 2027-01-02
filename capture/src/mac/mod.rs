//! macOS: cameras through AVFoundation, sound through Core Audio, screens and windows through
//! ScreenCaptureKit.

mod cameras;
mod pixels;
mod screens;
mod sound;
mod watch;

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureDevice, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use std::sync::Mutex;

pub use cameras::open as open_camera;
pub use screens::{open as open_screen, sources};
pub use sound::open as open_microphone;
pub use watch::watch;

use crate::{Access, Device, Permission};

pub fn devices() -> Vec<Device> {
    let mut devices = cameras::devices();
    devices.extend(sound::devices());
    devices
}

/// What AVFoundation calls it.
fn kind(access: Access) -> Option<&'static AVMediaType> {
    // SAFETY: they are constants.
    unsafe {
        match access {
            Access::Camera => AVMediaTypeVideo,
            Access::Microphone => AVMediaTypeAudio,
            Access::Screen => None,
        }
    }
}

pub fn permission(access: Access) -> Permission {
    let Some(kind) = kind(access) else {
        // It does not tell whether the user has said no.
        return if CGPreflightScreenCaptureAccess() {
            Permission::Granted
        } else {
            Permission::NotAsked
        };
    };
    // SAFETY: no preconditions.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(kind) } {
        AVAuthorizationStatus::Authorized => Permission::Granted,
        AVAuthorizationStatus::NotDetermined => Permission::NotAsked,
        _ => Permission::Denied,
    }
}

pub fn ask(access: Access, on_answer: Box<dyn FnOnce(bool) + Send>) {
    let Some(kind) = kind(access) else {
        return on_answer(CGRequestScreenCaptureAccess());
    };
    let on_answer = Mutex::new(Some(on_answer));
    let block = RcBlock::new(move |is_allowed: Bool| {
        let on_answer = on_answer
            .lock()
            .ok()
            .and_then(|mut on_answer| on_answer.take());
        if let Some(on_answer) = on_answer {
            on_answer(is_allowed.as_bool());
        }
    });
    // SAFETY: the block may be called on any thread, and what is in it can go there. If the
    // Info.plist of the program does not say why, macOS ends the program here.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(kind, &block) };
}
