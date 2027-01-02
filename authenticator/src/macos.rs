//! Security keys through IOKit, Bluetooth through CoreBluetooth, and Touch ID or the password.

use std::ffi::c_void;
use std::io::{self, ErrorKind};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_bluetooth::{
    CBAdvertisementDataServiceDataKey, CBCentralManager, CBCentralManagerDelegate,
    CBCentralManagerScanOptionAllowDuplicatesKey, CBManagerState, CBPeripheral, CBUUID,
};
use objc2_core_foundation::{
    CFDictionary, CFIndex, CFNumber, CFRetained, CFRunLoop, CFString, kCFRunLoopDefaultMode,
};
use objc2_foundation::{NSBundle, NSData, NSDictionary, NSError, NSNumber, NSObject, NSString};
use objc2_io_kit::{IOHIDDevice, IOHIDManager, IOHIDReportType, IOReturn};
use objc2_local_authentication::{LAContext, LAPolicy};

use crate::hid::{Piece, Wire};
use crate::phone::{NoRadio, Radio};
use crate::{Plugged, Verified};

const SUCCESS: IOReturn = 0;
const NOT_PERMITTED: IOReturn = 0xE000_02E2_u32 as IOReturn;
const USAGE_PAGE: i32 = 0xF1D0;
const USAGE: i32 = 1;
/// How long the thread of a key takes at most to notice that it is no longer needed.
const TURN: f64 = 0.25;

// Security keys

/// May be used by several threads.
struct Device {
    device: CFRetained<IOHIDDevice>,
    // Closes its devices when it goes.
    _manager: CFRetained<IOHIDManager>,
}

// SAFETY: IOKit takes reports for a device on any thread. What it calls back is only used by the
// one that the device is scheduled on.
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}

struct Raw {
    device: Arc<Device>,
    /// None once the key has been pulled out.
    heard: Receiver<Option<Piece>>,
    is_over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn all() -> Vec<Device> {
    let manager = IOHIDManager::new(None, 0);
    let (page, usage) = (CFNumber::new_i32(USAGE_PAGE), CFNumber::new_i32(USAGE));
    let keys = [
        &*CFString::from_static_str("DeviceUsagePage"),
        &*CFString::from_static_str("DeviceUsage"),
    ];
    let matching = CFDictionary::from_slices(&keys, &[&*page, &*usage]);
    // SAFETY: it holds the names and numbers that IOKit expects.
    unsafe { manager.set_device_matching(Some(matching.as_opaque())) };
    let Some(devices) = manager.devices() else {
        return Vec::new();
    };
    let mut all = vec![ptr::null::<c_void>(); devices.count() as usize];
    // SAFETY: there is room for all of them.
    unsafe { devices.values(all.as_mut_ptr()) };
    all.into_iter()
        .filter_map(|device| NonNull::new(device.cast_mut().cast::<IOHIDDevice>()))
        .map(|device| Device {
            // SAFETY: the set holds devices, and is still there.
            device: unsafe { CFRetained::retain(device) },
            _manager: manager.clone(),
        })
        .collect()
}

pub fn keys() -> Vec<Plugged> {
    all()
        .into_iter()
        .filter_map(|device| match Raw::open(device) {
            Ok(raw) => Some(Plugged::Key(Box::new(raw))),
            Err(NOT_PERMITTED) => Some(Plugged::Forbidden),
            Err(error) => {
                log::info!("security key: {error:#x}");
                None
            }
        })
        .collect()
}

unsafe extern "C-unwind" fn on_report(
    context: *mut c_void,
    result: IOReturn,
    _: *mut c_void,
    _: IOHIDReportType,
    _: u32,
    report: NonNull<u8>,
    length: CFIndex,
) {
    if result != SUCCESS || context.is_null() {
        return;
    }
    // SAFETY: `listen` has given it, and keeps it for as long as it is scheduled.
    let sender = unsafe { &*context.cast::<Sender<Option<Piece>>>() };
    let length = usize::try_from(length).unwrap_or(0).min(64);
    let mut piece = [0; 64];
    // SAFETY: so much of it has been written.
    piece[..length].copy_from_slice(unsafe { std::slice::from_raw_parts(report.as_ptr(), length) });
    let _ = sender.send(Some(piece));
}

unsafe extern "C-unwind" fn on_removal(context: *mut c_void, _: IOReturn, _: *mut c_void) {
    if !context.is_null() {
        // SAFETY: as in `on_report`.
        let sender = unsafe { &*context.cast::<Sender<Option<Piece>>>() };
        let _ = sender.send(None);
    }
}

/// Runs in a thread of its own until `is_over`.
fn listen(
    device: &Device,
    is_over: &AtomicBool,
    heard: Sender<Option<Piece>>,
    opened: &Sender<IOReturn>,
) {
    let device = &*device.device;
    let result = device.open(0);
    let (Some(run_loop), SUCCESS) = (CFRunLoop::current(), result) else {
        let _ = opened.send(result);
        return;
    };
    // SAFETY: the name is always there.
    let Some(mode) = (unsafe { kCFRunLoopDefaultMode }) else {
        return;
    };
    // Both are only let go of after the device has stopped using them.
    let report = Box::into_raw(Box::new([0_u8; 64]));
    let context = Box::into_raw(Box::new(heard));
    // SAFETY: the callbacks have the right types and run on this thread. What they use stays there
    // until they are taken back below.
    unsafe {
        let start = NonNull::new_unchecked(report.cast::<u8>());
        device.register_input_report_callback(start, 64, Some(on_report), context.cast());
        device.register_removal_callback(Some(on_removal), context.cast());
        device.schedule_with_run_loop(&run_loop, mode);
    }
    let _ = opened.send(SUCCESS);
    while !is_over.load(Ordering::SeqCst) {
        CFRunLoop::run_in_mode(Some(mode), TURN, true);
    }
    // SAFETY: as above. After this nothing calls back.
    unsafe {
        let start = NonNull::new_unchecked(report.cast::<u8>());
        device.register_input_report_callback(start, 64, None, ptr::null_mut());
        device.register_removal_callback(None, ptr::null_mut());
        device.unschedule_from_run_loop(&run_loop, mode);
        device.close(0);
        drop(Box::from_raw(report));
        drop(Box::from_raw(context));
    }
}

impl Raw {
    fn open(device: Device) -> Result<Self, IOReturn> {
        let device = Arc::new(device);
        let is_over = Arc::new(AtomicBool::new(false));
        let (sender, heard) = channel();
        let (opened, is_open) = channel();
        let thread = {
            let (device, is_over) = (device.clone(), is_over.clone());
            thread::Builder::new()
                .name("security key".into())
                .spawn(move || listen(&device, &is_over, sender, &opened))
                .map_err(|_| -1)?
        };
        let raw = Self {
            device,
            heard,
            is_over,
            thread: Some(thread),
        };
        match is_open.recv() {
            Ok(SUCCESS) => Ok(raw),
            Ok(error) => Err(error),
            Err(_) => Err(-1),
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::SeqCst);
        // So that the key is closed when it is opened again.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Wire for Raw {
    fn write(&mut self, piece: &Piece) -> io::Result<()> {
        // SAFETY: the system copies as many bytes as it is told.
        let result = unsafe {
            let start = NonNull::from(piece).cast();
            (self.device.device).set_report(IOHIDReportType::Output, 0, start, 64)
        };
        match result {
            SUCCESS => Ok(()),
            error => Err(io::Error::other(format!("IOKit {error:#x}"))),
        }
    }

    fn read(&mut self, patience: Duration) -> io::Result<Option<Piece>> {
        match self.heard.recv_timeout(patience) {
            Ok(Some(piece)) => Ok(Some(piece)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Ok(None) | Err(RecvTimeoutError::Disconnected) => Err(ErrorKind::UnexpectedEof.into()),
        }
    }
}

// Touch ID or the password

pub fn verify(reason: &str, is_cancelled: &dyn Fn() -> bool) -> Verified {
    const GLANCE: Duration = Duration::from_millis(100);
    // With Touch ID if there is one, otherwise with the password of the account.
    let policy = LAPolicy::DeviceOwnerAuthentication;
    // SAFETY: a new context is only used here.
    let context = unsafe { LAContext::new() };
    // SAFETY: as above.
    if let Err(error) = unsafe { context.canEvaluatePolicy_error(policy) } {
        log::info!("Touch ID: {error}");
        return Verified::Unable;
    }
    let (sender, answer) = channel();
    let sender = Mutex::new(sender);
    let reply = RcBlock::new(move |is_right: Bool, _: *mut NSError| {
        if let Ok(sender) = sender.lock() {
            let _ = sender.send(is_right.as_bool());
        }
    });
    // SAFETY: the block may run on any thread, and what is in it can go there.
    unsafe {
        let reason = NSString::from_str(reason);
        context.evaluatePolicy_localizedReason_reply(policy, &reason, &reply);
    }
    loop {
        match answer.recv_timeout(GLANCE) {
            Ok(true) => return Verified::Yes,
            Ok(false) | Err(RecvTimeoutError::Disconnected) => return Verified::No,
            Err(RecvTimeoutError::Timeout) if is_cancelled() => {
                // SAFETY: this may be done at any time. It takes the system's window away.
                unsafe { context.invalidate() };
                return Verified::No;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

// Bluetooth

/// Under which numbers phones say it: that of FIDO, and an older one of Google.
const SERVICES: [&str; 2] = ["FFF9", "FDE2"];
/// Without this in Info.plist, macOS ends the program as soon as it looks at Bluetooth.
const PURPOSE: &str = "NSBluetoothAlwaysUsageDescription";
const START: Duration = Duration::from_secs(1);

enum News {
    IsOn,
    Problem(NoRadio),
    Heard(Vec<u8>),
}

struct Hearer {
    /// Only the queue uses it.
    news: Sender<News>,
}

define_class!(
    // SAFETY: nothing is asked of those that inherit from NSObject, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Hearer]
    struct Delegate;

    // SAFETY: it asks for nothing.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the functions have the types that the system gives.
    unsafe impl CBCentralManagerDelegate for Delegate {
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn changed(&self, manager: &CBCentralManager) {
            // SAFETY: the manager is used on its own queue here.
            let news = match unsafe { manager.state() } {
                CBManagerState::PoweredOn => {
                    scan(manager);
                    News::IsOn
                }
                CBManagerState::PoweredOff => News::Problem(NoRadio::Off),
                CBManagerState::Unauthorized => News::Problem(NoRadio::Forbidden),
                CBManagerState::Unsupported => News::Problem(NoRadio::Missing),
                // It asks the person, or starts again.
                _ => return,
            };
            let _ = self.ivars().news.send(news);
        }

        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        fn heard(
            &self,
            _: &CBCentralManager,
            _: &CBPeripheral,
            data: &NSDictionary<NSString, AnyObject>,
            _: &NSNumber,
        ) {
            // SAFETY: the name is always there.
            let data = data.objectForKey(unsafe { CBAdvertisementDataServiceDataKey });
            let Some(data) = data.and_then(|data| data.downcast::<NSDictionary>().ok()) else {
                return;
            };
            for service in SERVICES {
                // SAFETY: these are numbers as it wants them.
                let service = unsafe { CBUUID::UUIDWithString(&NSString::from_str(service)) };
                let bytes = data.objectForKey(&service);
                if let Some(bytes) = bytes.and_then(|bytes| bytes.downcast::<NSData>().ok()) {
                    let _ = self.ivars().news.send(News::Heard(bytes.to_vec()));
                }
            }
        }
    }
);

fn scan(manager: &CBCentralManager) {
    let yes = NSNumber::new_bool(true);
    // SAFETY: the name is always there.
    let again = unsafe { CBCentralManagerScanOptionAllowDuplicatesKey };
    let options = NSDictionary::<NSString, AnyObject>::from_slices(&[again], &[&***yes]);
    // All services, because phones put the number only beside the data.
    // SAFETY: the option is the one that belongs to that name.
    unsafe { manager.scanForPeripheralsWithServices_options(None, Some(&options)) };
}

impl Delegate {
    fn new(news: Sender<News>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Hearer { news });
        // SAFETY: that is how an NSObject begins.
        unsafe { msg_send![super(this), init] }
    }
}

struct Central {
    manager: Retained<CBCentralManager>,
    news: Receiver<News>,
    // The manager does not keep it.
    _delegate: Retained<Delegate>,
    _queue: DispatchRetained<DispatchQueue>,
}

pub fn radio() -> Result<Box<dyn Radio>, NoRadio> {
    let purpose = NSBundle::mainBundle().objectForInfoDictionaryKey(&NSString::from_str(PURPOSE));
    if purpose.is_none() {
        log::warn!("Bluetooth: only the app may use it");
        return Err(NoRadio::Missing);
    }
    let (sender, news) = channel();
    let delegate = Delegate::new(sender);
    let queue = DispatchQueue::new("com.sanderlingbrowser.bluetooth", None);
    // SAFETY: the delegate can be used on the queue, as it only holds a sender.
    let manager = unsafe {
        let hearer = ProtocolObject::from_ref(&*delegate);
        CBCentralManager::initWithDelegate_queue(
            CBCentralManager::alloc(),
            Some(hearer),
            Some(&queue),
        )
    };
    let central = Central {
        manager,
        news,
        _delegate: delegate,
        _queue: queue,
    };
    // The first time, the system asks the person, which takes longer than this.
    match central.news.recv_timeout(START) {
        Ok(News::Problem(problem)) => Err(problem),
        _ => Ok(Box::new(central)),
    }
}

impl Radio for Central {
    fn listen(&mut self, patience: Duration) -> Result<Option<Vec<u8>>, NoRadio> {
        match self.news.recv_timeout(patience) {
            Ok(News::Heard(heard)) => Ok(Some(heard)),
            Ok(News::Problem(problem)) => Err(problem),
            Ok(News::IsOn) | Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(NoRadio::Missing),
        }
    }
}

impl Drop for Central {
    fn drop(&mut self) {
        // SAFETY: these may be used on any thread. Afterwards nothing is called any more.
        unsafe {
            self.manager.stopScan();
            self.manager.setDelegate(None);
        }
    }
}
