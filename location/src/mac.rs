//! macOS: Core Location. It calls back on the thread that has started it, which must be the main
//! one, as that has the loop it needs.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_core_location::{
    CLAuthorizationStatus, CLError, CLLocation, CLLocationManager, CLLocationManagerDelegate,
    kCLLocationAccuracyBest, kCLLocationAccuracyHundredMeters,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};

use crate::{OnNews, Position, Problem};

define_class!(
    // SAFETY: NSObject has no rules for classes made of it, and this has no `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "SanderlingLocationDelegate"]
    #[ivars = OnNews]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl CLLocationManagerDelegate for Delegate {
        #[unsafe(method(locationManager:didUpdateLocations:))]
        fn updated(&self, _: &CLLocationManager, locations: &NSArray<CLLocation>) {
            // The newest is the last.
            if let Some(location) = locations.lastObject() {
                (self.ivars())(Ok(read(&location)));
            }
        }

        #[unsafe(method(locationManager:didFailWithError:))]
        fn failed(&self, manager: &CLLocationManager, error: &NSError) {
            // SAFETY: it only reads.
            let status = unsafe { manager.authorizationStatus() };
            match CLError(error.code()) {
                // The user still has to answer the system.
                CLError::Denied if status == CLAuthorizationStatus::NotDetermined => {}
                // It goes on trying.
                CLError::LocationUnknown => {}
                CLError::Denied => (self.ivars())(Err(Problem::Denied)),
                _ => {
                    let text = error.localizedDescription().to_string();
                    (self.ivars())(Err(Problem::Failed(text)));
                }
            }
        }

        /// Also called once at the start, with what was decided before.
        #[unsafe(method(locationManagerDidChangeAuthorization:))]
        fn decided(&self, manager: &CLLocationManager) {
            // SAFETY: on the thread of the manager, which is the main one.
            unsafe {
                match manager.authorizationStatus() {
                    CLAuthorizationStatus::NotDetermined => {}
                    CLAuthorizationStatus::Denied | CLAuthorizationStatus::Restricted => {
                        (self.ivars())(Err(Problem::Denied));
                    }
                    _ => manager.startUpdatingLocation(),
                }
            }
        }
    }
);

impl Delegate {
    fn new(on_news: OnNews) -> Retained<Self> {
        let this = Self::alloc().set_ivars(on_news);
        // SAFETY: `init` of NSObject has this signature.
        unsafe { msg_send![super(this), init] }
    }
}

pub struct Running {
    manager: Option<Retained<CLLocationManager>>,
    /// The manager does not keep it.
    _delegate: Option<Retained<Delegate>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(manager) = &self.manager {
            // SAFETY: no preconditions, and it is the thread that made it, as this cannot be sent.
            unsafe {
                manager.stopUpdatingLocation();
                manager.setDelegate(None);
            }
        }
    }
}

pub fn follow(_: &str, is_precise: bool, on_news: OnNews) -> Running {
    if MainThreadMarker::new().is_none() {
        on_news(Err(Problem::Failed("this is not the main thread".into())));
        return Running { manager: None, _delegate: None };
    }
    let delegate = Delegate::new(on_news);
    // SAFETY: on the main thread, and the delegate lasts as long as the manager uses it. If the
    // Info.plist of the program does not say why, macOS only refuses.
    let manager = unsafe {
        let manager = CLLocationManager::new();
        manager.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        manager.setDesiredAccuracy(match is_precise {
            true => kCLLocationAccuracyBest,
            false => kCLLocationAccuracyHundredMeters,
        });
        if manager.authorizationStatus() == CLAuthorizationStatus::NotDetermined {
            manager.requestWhenInUseAuthorization();
        }
        manager.startUpdatingLocation();
        manager
    };
    Running { manager: Some(manager), _delegate: Some(delegate) }
}

fn read(location: &CLLocation) -> Position {
    // SAFETY: these only read.
    unsafe {
        let place = location.coordinate();
        let vertical = location.verticalAccuracy();
        // What is not known has a number below 0.
        let altitude = (vertical > 0.0).then(|| location.ellipsoidalAltitude());
        Position {
            latitude: place.latitude,
            longitude: place.longitude,
            accuracy: location.horizontalAccuracy(),
            altitude,
            altitude_accuracy: altitude.map(|_| vertical),
            heading: Some(location.course()),
            speed: Some(location.speed()),
        }
    }
}
