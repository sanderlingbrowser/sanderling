//! Hearing of devices that come and go.

use std::sync::Arc;

use objc2_av_foundation::{
    AVCaptureDeviceWasConnectedNotification, AVCaptureDeviceWasDisconnectedNotification,
};
use objc2_core_audio::*;

use super::cameras::Observer;
use super::sound::Listener;
use crate::Running;

pub fn watch(on_change: Box<dyn Fn() + Send + Sync>) -> Option<Running> {
    let on_change: Arc<dyn Fn() + Send + Sync> = on_change.into();
    // SAFETY: they are constants.
    let names = unsafe {
        [
            AVCaptureDeviceWasConnectedNotification,
            AVCaptureDeviceWasDisconnectedNotification,
        ]
    };
    let observers = names.map(|name| {
        let on_change = on_change.clone();
        Observer::new(name, None, move || on_change())
    });
    let properties = [
        kAudioHardwarePropertyDevices,
        kAudioHardwarePropertyDefaultInputDevice,
        kAudioHardwarePropertyDefaultOutputDevice,
    ];
    let listeners = properties.map(|name| {
        let on_change = on_change.clone();
        let system = kAudioObjectSystemObject as AudioObjectID;
        Listener::new(system, name, Box::new(move || on_change()))
    });
    Some(Box::new((observers, listeners)))
}
