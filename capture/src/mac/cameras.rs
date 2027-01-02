//! Cameras through AVFoundation.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::*;
use objc2_core_foundation::CFString;
use objc2_core_media::{CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetDimensions};
use objc2_core_video::kCVPixelBufferPixelFormatTypeKey;
use objc2_foundation::{
    NSDictionary, NSNotification, NSNotificationCenter, NSNotificationName, NSNumber, NSObject,
    NSString,
};

use super::pixels;
use crate::mode::{Mode, nearest};
use crate::{Access, Device, Kind, OnEnd, OnPicture, Permission, Problem, Running, Wish, failed};

pub fn devices() -> Vec<Device> {
    // SAFETY: they are constants, and listing opens nothing and asks nobody.
    unsafe {
        let Some(video) = AVMediaTypeVideo else {
            return Vec::new();
        };
        let default = AVCaptureDevice::defaultDeviceWithMediaType(video);
        let default = default.map(|device| device.uniqueID().to_string());
        // What replaces it wants to know all kinds that there are, and each version has new ones.
        #[allow(deprecated)]
        let devices = AVCaptureDevice::devicesWithMediaType(video);
        devices
            .iter()
            .map(|device| {
                let id = device.uniqueID().to_string();
                let label = device.localizedName().to_string();
                let is_built_in =
                    *device.deviceType() == *AVCaptureDeviceTypeBuiltInWideAngleCamera;
                Device {
                    is_default: default.as_ref() == Some(&id),
                    id,
                    kind: Kind::Camera,
                    // As sound.rs does it: macOS has no common number for a camera and its
                    // microphone, but they have the same name.
                    group: if is_built_in {
                        super::sound::BUILT_IN.into()
                    } else {
                        label.clone()
                    },
                    label,
                }
            })
            .collect()
    }
}

struct Hearer {
    /// Only the queue uses it.
    on_picture: RefCell<OnPicture>,
}

define_class!(
    // SAFETY: nothing is asked of those that inherit from NSObject, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Hearer]
    struct Delegate;

    // SAFETY: it asks for nothing.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the function has the types that the system gives.
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Delegate {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn hear(&self, _: &AVCaptureOutput, sample: &CMSampleBuffer, _: &AVCaptureConnection) {
            if let Some(picture) = pixels::read(sample, None)
                && let Ok(mut on_picture) = self.ivars().on_picture.try_borrow_mut()
            {
                on_picture(picture);
            }
        }
    }
);

impl Delegate {
    fn new(on_picture: OnPicture) -> Retained<Self> {
        let on_picture = RefCell::new(on_picture);
        let this = Self::alloc().set_ivars(Hearer { on_picture });
        // SAFETY: that is how an NSObject begins.
        unsafe { msg_send![super(this), init] }
    }
}

/// Calls back for a kind of news, until it is dropped.
pub struct Observer(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: the center of notifications may be used on any thread, which is all this is for.
unsafe impl Send for Observer {}

impl Observer {
    pub fn new(
        name: &NSNotificationName,
        about: Option<&AnyObject>,
        on_news: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| on_news());
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: the block may be called on any thread, and what is in it can go there.
        Self(unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), about, None, &block)
        })
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        let observer: &AnyObject = (*self.0).as_ref();
        // SAFETY: it is what the center gave out.
        unsafe { center.removeObserver(observer) };
    }
}

struct Camera {
    session: Retained<AVCaptureSession>,
    output: Retained<AVCaptureVideoDataOutput>,
    queue: DispatchRetained<DispatchQueue>,
    // The output does not keep it.
    _delegate: Retained<Delegate>,
    _observers: Vec<Observer>,
}

// SAFETY: a session may be used on any thread, one after the other, and the delegate is only used
// by the queue.
unsafe impl Send for Camera {}

impl Drop for Camera {
    fn drop(&mut self) {
        self._observers.clear();
        // SAFETY: no preconditions. The first returns when the camera is off. The last waits for
        // a picture that is under way, so that nothing calls the delegate any more.
        unsafe {
            self.session.stopRunning();
            self.output.setSampleBufferDelegate_queue(None, None);
        }
        self.queue.exec_sync(|| {});
    }
}

pub fn open(
    id: Option<&str>,
    wish: Wish,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Mode, Running), Problem> {
    // Otherwise the system would ask now, and send black pictures until there is an answer.
    if super::permission(Access::Camera) != Permission::Granted {
        return Err(Problem::Denied);
    }
    // SAFETY: calls that the documentation allows on any thread. Whatever would throw an
    // exception, which would end the program, is asked about before.
    unsafe {
        let video = AVMediaTypeVideo.ok_or(Problem::NotFound)?;
        let device = match id {
            Some(id) => AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id)),
            None => AVCaptureDevice::defaultDeviceWithMediaType(video),
        };
        let device = device
            .filter(|device| device.hasMediaType(video))
            .ok_or(Problem::NotFound)?;
        // It fails if another program has the camera for itself.
        let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device)
            .map_err(|_| Problem::Busy)?;

        let output = AVCaptureVideoDataOutput::new();
        output.setAlwaysDiscardsLateVideoFrames(true);
        let key: &CFString = kCVPixelBufferPixelFormatTypeKey;
        let key = &*std::ptr::from_ref(key).cast::<NSString>();
        let format = NSNumber::new_u32(pixels::NV12);
        let settings = NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[&*format]);
        output.setVideoSettings(Some(&settings));
        let delegate = Delegate::new(on_picture);
        let queue = DispatchQueue::new("Camera", None);
        let heard = ProtocolObject::from_ref(&*delegate);
        output.setSampleBufferDelegate_queue(Some(heard), Some(&queue));

        let session = AVCaptureSession::new();
        if !session.canAddInput(&input) {
            return Err(Problem::Busy);
        }
        session.beginConfiguration();
        session.addInput(&input);
        let is_added = session.canAddOutput(&output);
        if is_added {
            session.addOutput(&output);
        }
        session.commitConfiguration();
        if !is_added {
            return Err(failed("the camera gives no pictures"));
        }

        // As the end can be told in more than one way.
        let on_end = Arc::new(Mutex::new(Some(on_end)));
        let end = |problem: Problem| {
            let on_end = on_end.clone();
            move || {
                let on_end = on_end.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(on_end) = on_end {
                    on_end(problem.clone());
                }
            }
        };
        let gone = AVCaptureDeviceWasDisconnectedNotification;
        let broken = AVCaptureSessionRuntimeErrorNotification;
        let why = Problem::Failed("the session stopped".into());
        let observers = vec![
            Observer::new(gone, Some((*device).as_ref()), end(Problem::NotFound)),
            Observer::new(broken, Some((*session).as_ref()), end(why)),
        ];
        // From here on, dropping it cleans up.
        let camera = Camera {
            session,
            output,
            queue,
            _delegate: delegate,
            _observers: observers,
        };

        let mode = {
            // The session would pick a mode of its own if this were not locked when it starts.
            device.lockForConfiguration().map_err(|_| Problem::Busy)?;
            let mode = set_mode(&device, wish);
            camera.session.startRunning();
            device.unlockForConfiguration();
            mode.ok_or_else(|| failed("no mode that we know"))?
        };
        if !camera.session.isRunning() {
            return Err(failed("the camera does not start"));
        }
        Ok((mode, Box::new(camera)))
    }
}

/// Safety: the device must be locked.
unsafe fn set_mode(device: &AVCaptureDevice, wish: Wish) -> Option<Mode> {
    // SAFETY: only formats and lengths of time that the device has named are set, as others throw
    // an exception.
    unsafe {
        let mut modes = Vec::new();
        for format in device.formats().iter() {
            let size = CMVideoFormatDescriptionGetDimensions(&format.formatDescription());
            for range in format.videoSupportedFrameRateRanges().iter() {
                let (least, most) = (range.minFrameRate(), range.maxFrameRate());
                let rate = wish.frame_rate.min(most).max(least);
                let time = if rate >= most {
                    range.minFrameDuration()
                } else if rate <= least {
                    range.maxFrameDuration()
                } else {
                    // Between the two.
                    CMTime::new(1_000_000, (rate * 1_000_000.0).round() as i32)
                };
                let mode = Mode {
                    width: size.width.max(0) as u32,
                    height: size.height.max(0) as u32,
                    frame_rate: rate,
                    is_packed: false,
                };
                modes.push((mode, format.clone(), time));
            }
        }
        let only: Vec<Mode> = modes.iter().map(|(mode, ..)| *mode).collect();
        let (mode, format, time) = modes.swap_remove(nearest(&only, wish)?);
        device.setActiveFormat(&format);
        device.setActiveVideoMinFrameDuration(time);
        device.setActiveVideoMaxFrameDuration(time);
        Some(mode)
    }
}
