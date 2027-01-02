//! Hearing of devices that come and go.

use std::ffi::c_void;
use std::sync::Arc;

use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::KSCATEGORY_VIDEO_CAMERA;
use windows::core::{PCWSTR, Result, implement};

use super::sound::enumerator;
use super::{Ready, Worker};
use crate::Running;

type OnChange = Arc<dyn Fn() + Send + Sync>;

#[implement(IMMNotificationClient)]
struct Sounds(OnChange);

impl IMMNotificationClient_Impl for Sounds_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        (self.0)();
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        (self.0)();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        (self.0)();
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        // It comes for each role.
        if role == eCommunications {
            (self.0)();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        // Those come often, and are about loudness and the like.
        Ok(())
    }
}

unsafe extern "system" fn hear_camera(
    _: HCMNOTIFICATION,
    on_change: *const c_void,
    _: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    // SAFETY: it is the address of `on_change` below, which outlives this.
    unsafe { (*on_change.cast::<OnChange>())() };
    0
}

pub fn watch(on_change: Box<dyn Fn() + Send + Sync>) -> Option<Running> {
    let on_change: OnChange = on_change.into();
    // The thread only keeps Windows' objects alive.
    let run = move |ready: Ready<()>, _, receiver: std::sync::mpsc::Receiver<Option<()>>| {
        let sounds: IMMNotificationClient = Sounds(on_change.clone()).into();
        let devices = enumerator().ok();
        let mut cameras = HCMNOTIFICATION::default();
        // SAFETY: what is called exists until both are undone below, which wait for calls that
        // are under way.
        unsafe {
            if let Some(devices) = &devices {
                let _ = devices.RegisterEndpointNotificationCallback(&sounds);
            }
            let only = CM_NOTIFY_FILTER {
                cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
                FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
                u: CM_NOTIFY_FILTER_0 {
                    DeviceInterface: CM_NOTIFY_FILTER_0_0 {
                        ClassGuid: KSCATEGORY_VIDEO_CAMERA,
                    },
                },
                ..Default::default()
            };
            let data = (&raw const on_change).cast();
            let result =
                CM_Register_Notification(&only, Some(data), Some(hear_camera), &mut cameras);
            let _ = ready.send(Ok(()));
            let _ = receiver.recv();
            if result == CR_SUCCESS {
                CM_Unregister_Notification(cameras);
            }
            if let Some(devices) = &devices {
                let _ = devices.UnregisterEndpointNotificationCallback(&sounds);
            }
        }
    };
    let (_, worker) = Worker::<()>::start("Device changes", run).ok()?;
    Some(Box::new(worker))
}
