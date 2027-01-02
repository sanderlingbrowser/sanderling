//! Windows: cameras through Media Foundation, sound through WASAPI, screens and windows through
//! Windows.Graphics.Capture.

mod cameras;
mod drawn;
mod screens;
mod sound;
mod watch;

use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::thread::JoinHandle;

use windows::Security::Authorization::AppCapabilityAccess::{
    AppCapability, AppCapabilityAccessStatus,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_NOT_FOUND};
use windows::Win32::Media::Audio::{AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED};
use windows::Win32::Media::MediaFoundation::{
    MF_E_HW_MFT_FAILED_START_STREAMING, MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED,
    MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{Error, HRESULT, HSTRING};

pub use cameras::open as open_camera;
pub use screens::{open as open_screen, sources};
pub use sound::open as open_microphone;
pub use watch::watch;

use crate::{Access, Device, Permission, Problem, failed};

/// Windows' objects for this thread, while this exists.
struct Com(bool);

impl Com {
    fn new() -> Self {
        // SAFETY: undone below, if it worked. It does not if the thread uses them in another way,
        // which is as good.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: see above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Does something on a thread of its own, as that of the caller may use Windows' objects in a
/// way that waits for its window.
fn apart<T: Send>(action: impl FnOnce() -> T + Send) -> Option<T> {
    let run = || {
        let _com = Com::new();
        action()
    };
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().spawn_scoped(scope, run);
        thread.ok()?.join().ok()
    })
}

/// A thread that has a device, and stops with it before `drop` returns.
struct Worker<M> {
    /// None says that it is time to stop.
    sender: Sender<Option<M>>,
    thread: Option<JoinHandle<()>>,
}

/// Through which the thread says how opening went.
type Ready<T> = SyncSender<Result<T, Problem>>;

impl<M: Send + 'static> Worker<M> {
    /// Returns what the thread says once the device is open.
    fn start<T: Send + 'static>(
        name: &str,
        run: impl FnOnce(Ready<T>, Sender<Option<M>>, Receiver<Option<M>>) + Send + 'static,
    ) -> Result<(T, Self), Problem> {
        let (sender, receiver) = channel();
        let (ready, opened) = sync_channel(1);
        let other = sender.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _com = Com::new();
                run(ready, other, receiver);
            })
            .map_err(failed)?;
        let worker = Self {
            sender,
            thread: Some(thread),
        };
        let result = opened.recv().map_err(|_| failed("it stopped at once"))?;
        Ok((result?, worker))
    }
}

impl<M> Drop for Worker<M> {
    fn drop(&mut self) {
        let _ = self.sender.send(None);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn problem(error: Error) -> Problem {
    problem_of(error.code())
}

fn problem_of(code: HRESULT) -> Problem {
    match code {
        E_ACCESSDENIED => Problem::Denied,
        AUDCLNT_E_DEVICE_INVALIDATED | MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED => Problem::NotFound,
        AUDCLNT_E_DEVICE_IN_USE
        | MF_E_HW_MFT_FAILED_START_STREAMING
        | MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED => Problem::Busy,
        code if code == ERROR_NOT_FOUND.to_hresult() => Problem::NotFound,
        code => failed(format!("{} ({:#010x})", code.message(), code.0)),
    }
}

pub fn devices() -> Vec<Device> {
    apart(|| {
        let mut devices = cameras::devices();
        devices.extend(sound::devices());
        devices
    })
    .unwrap_or_default()
}

/// The switches of the settings for the camera and the microphone that are for all programs
/// without a package.
pub fn permission(access: Access) -> Permission {
    let name = match access {
        Access::Camera => "webcam",
        Access::Microphone => "microphone",
        Access::Screen => return Permission::Granted,
    };
    let status = apart(|| AppCapability::Create(&HSTRING::from(name))?.CheckAccess());
    match status {
        Some(Ok(
            AppCapabilityAccessStatus::DeniedBySystem | AppCapabilityAccessStatus::DeniedByUser,
        )) => Permission::Denied,
        // Older versions cannot say. It shows when the device is opened.
        _ => Permission::Granted,
    }
}

pub fn ask(access: Access, on_answer: Box<dyn FnOnce(bool) + Send>) {
    on_answer(permission(access) == Permission::Granted);
}
