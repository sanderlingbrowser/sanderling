//! Screens and windows through ScreenCaptureKit. That came with macOS 12.3, so it is looked for
//! when it is needed: a program that is linked with it does not start on older versions.

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::sync::mpsc::channel;
use std::sync::{Arc, LazyLock, Mutex, Once, PoisonError};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::ffi::class_addProtocol;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol};
use objc2::{AnyThread, ClassType, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFDictionary, CGPoint, CGRect, CGSize};
use objc2_core_graphics::*;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSObject, NSString};

use super::pixels;
use crate::repeat::Repeat;
use crate::{
    Access, OnEnd, OnPicture, Permission, Picture, Problem, Running, Source, SourceKind, Wish,
    failed,
};

/// How long the system may take for an answer.
const PATIENCE: Duration = Duration::from_secs(10);

const SCREEN: &str = "mac-screen:";
const WINDOW: &str = "mac-window:";

/// Objects of the system that may go to another thread.
struct Carried<T>(T);

// SAFETY: only for those that ScreenCaptureKit gives, which hands them from thread to thread
// itself.
unsafe impl<T> Send for Carried<T> {}

/// What `SCStreamFrameInfo…` are called, and the classes by name.
struct Kit {
    scale: Retained<NSString>,
    content_scale: Retained<NSString>,
    content: Retained<NSString>,
}

// SAFETY: strings do not change.
unsafe impl Send for Kit {}
// SAFETY: as above.
unsafe impl Sync for Kit {}

fn kit() -> Result<&'static Kit, Problem> {
    static KIT: LazyLock<Option<Kit>> = LazyLock::new(|| {
        let path = c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit";
        // SAFETY: the framework does nothing when it is loaded, and it stays loaded.
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
        if library.is_null() {
            return None;
        }
        let find = |name: &CStr| {
            // SAFETY: these are constants, each the address of a string.
            unsafe {
                let place = libc::dlsym(library, name.as_ptr()).cast::<*mut NSString>();
                Retained::retain(*place.as_ref()?)
            }
        };
        Some(Kit {
            scale: find(c"SCStreamFrameInfoScaleFactor")?,
            content_scale: find(c"SCStreamFrameInfoContentScale")?,
            content: find(c"SCStreamFrameInfoContentRect")?,
        })
    });
    KIT.as_ref().ok_or_else(|| failed("this needs macOS 12.3"))
}

fn class(name: &CStr) -> Result<&'static AnyClass, Problem> {
    AnyClass::get(name).ok_or_else(|| failed("this needs a newer macOS"))
}

/// Says what went wrong, by the numbers of `SCStreamError`.
fn problem(error: Option<&NSError>) -> Problem {
    let Some(error) = error else {
        return failed("the system does not say why");
    };
    match error.code() {
        -3801 => Problem::Denied,
        // The user stopped it in the menu bar, or it is gone.
        -3817 | -3815 | -3814 | -3813 => Problem::NotFound,
        _ => failed(error.localizedDescription()),
    }
}

/// Everything that can be shared now. The user must have allowed it before, or macOS asks.
fn content() -> Result<Retained<AnyObject>, Problem> {
    kit()?;
    if super::permission(Access::Screen) != Permission::Granted {
        return Err(Problem::Denied);
    }
    let (sender, receiver) = channel();
    let block = RcBlock::new(move |content: *mut AnyObject, error: *mut NSError| {
        // SAFETY: both are null or objects.
        let answer = unsafe {
            Retained::retain(content)
                .ok_or_else(|| problem(error.as_ref()))
                .map(Carried)
        };
        let _ = sender.send(answer);
    });
    let block: &DynBlock<dyn Fn(*mut AnyObject, *mut NSError)> = &block;
    let all = class(c"SCShareableContent")?;
    // SAFETY: the types are those of SCShareableContent.h.
    unsafe {
        let _: () = msg_send![
            all,
            getShareableContentExcludingDesktopWindows: true,
            onScreenWindowsOnly: true,
            completionHandler: block
        ];
    }
    let answer = receiver.recv_timeout(PATIENCE);
    Ok(answer.map_err(|_| failed("the system does not answer"))??.0)
}

struct Target {
    id: String,
    kind: SourceKind,
    title: String,
    /// Of the screen or the window.
    number: u32,
    /// In pixels.
    size: (u32, u32),
    /// Which part of all content this is.
    filter: Retained<AnyObject>,
}

/// How many pixels there are for a point on a screen.
fn scale(screen: u32, width: f64) -> f64 {
    let mode = CGDisplayCopyDisplayMode(screen);
    let pixels = CGDisplayMode::pixel_width(mode.as_deref()) as f64;
    let scale = pixels / width;
    if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    }
}

fn targets() -> Result<Vec<Target>, Problem> {
    let content = content()?;
    let filter = class(c"SCContentFilter")?;
    let mut targets = Vec::new();
    // SAFETY: the types are those of SCShareableContent.h and SCStream.h.
    unsafe {
        let screens: Retained<NSArray<AnyObject>> = msg_send![&*content, displays];
        let mut places = Vec::new();
        for (at, screen) in screens.iter().enumerate() {
            let number: u32 = msg_send![&*screen, displayID];
            let place: CGRect = msg_send![&*screen, frame];
            let scale = scale(number, place.size.width);
            places.push((place, scale));
            let none = NSArray::<AnyObject>::new();
            let new: Allocated<AnyObject> = msg_send![filter, alloc];
            let filter = msg_send![new, initWithDisplay: &*screen, excludingWindows: &*none];
            targets.push(Target {
                id: format!("{SCREEN}{number}"),
                kind: SourceKind::Screen,
                title: match screens.len() {
                    1 => "Screen".into(),
                    _ => format!("Screen {}", at + 1),
                },
                number,
                size: pixels(place.size, scale),
                filter,
            });
        }
        let windows: Retained<NSArray<AnyObject>> = msg_send![&*content, windows];
        for window in windows.iter() {
            // Menus, the Dock and the like are on others.
            let layer: isize = msg_send![&*window, windowLayer];
            let place: CGRect = msg_send![&*window, frame];
            if layer != 0 || place.size.width < 40.0 || place.size.height < 40.0 {
                continue;
            }
            let title: Option<Retained<NSString>> = msg_send![&*window, title];
            let app: Option<Retained<AnyObject>> = msg_send![&*window, owningApplication];
            let app: Option<Retained<NSString>> = match &app {
                Some(app) => msg_send![&**app, applicationName],
                None => None,
            };
            let [title, app] = [title, app].map(|text| text.map(|text| text.to_string()));
            let title = match (title.unwrap_or_default(), app.unwrap_or_default()) {
                (title, app) if title.is_empty() => app,
                (title, app) if app.is_empty() => title,
                (title, app) => format!("{title} - {app}"),
            };
            if title.is_empty() {
                continue;
            }
            // Of the screen that has its middle.
            let middle = CGPoint {
                x: place.origin.x + place.size.width / 2.0,
                y: place.origin.y + place.size.height / 2.0,
            };
            let is_on = |(screen, _): &&(CGRect, f64)| {
                let (x, y) = (middle.x - screen.origin.x, middle.y - screen.origin.y);
                (0.0..screen.size.width).contains(&x) && (0.0..screen.size.height).contains(&y)
            };
            let scale = places.iter().find(is_on).map_or(1.0, |(_, scale)| *scale);
            let number: u32 = msg_send![&*window, windowID];
            let new: Allocated<AnyObject> = msg_send![filter, alloc];
            let filter = msg_send![new, initWithDesktopIndependentWindow: &*window];
            targets.push(Target {
                id: format!("{WINDOW}{number}"),
                kind: SourceKind::Window,
                title,
                number,
                size: pixels(place.size, scale),
                filter,
            });
        }
    }
    Ok(targets)
}

fn pixels(size: CGSize, scale: f64) -> (u32, u32) {
    let side = |side: f64| (side * scale).round() as u32;
    (side(size.width), side(size.height))
}

/// How pictures should come.
fn configuration(
    size: (u32, u32),
    wish: Wish,
    show_cursor: bool,
) -> Result<Retained<AnyObject>, Problem> {
    let class = class(c"SCStreamConfiguration")?;
    // In millionths of a second.
    // SAFETY: no preconditions.
    let pause = unsafe { CMTime::new((1e6 / wish.frame_rate).round() as i64, 1_000_000) };
    // SAFETY: the types are those of SCStream.h.
    unsafe {
        let new: Retained<AnyObject> = msg_send![class, new];
        let _: () = msg_send![&*new, setWidth: size.0 as usize];
        let _: () = msg_send![&*new, setHeight: size.1 as usize];
        let _: () = msg_send![&*new, setMinimumFrameInterval: pause];
        let _: () = msg_send![&*new, setPixelFormat: pixels::BGRA];
        let _: () = msg_send![&*new, setShowsCursor: show_cursor];
        Ok(new)
    }
}

pub fn sources(previews: bool) -> Result<Vec<Source>, Problem> {
    let small = Wish {
        width: 320,
        height: 320,
        frame_rate: 1.0,
    };
    let targets = targets()?;
    let (sender, received) = channel();
    let mut asked = 0;
    // Since macOS 14. Before it there are only titles.
    if let Some(camera) = AnyClass::get(c"SCScreenshotManager").filter(|_| previews) {
        for (at, target) in targets.iter().enumerate() {
            let size = small.fit(target.size.0, target.size.1);
            let configuration = configuration(size, small, false)?;
            let sender = sender.clone();
            let block = RcBlock::new(move |sample: *mut CMSampleBuffer, _: *mut NSError| {
                // SAFETY: it is null or an object.
                let picture = unsafe { sample.as_ref() };
                let picture = picture.and_then(|sample| pixels::read(sample, None));
                let _ = sender.send((at, picture));
            });
            let block: &DynBlock<dyn Fn(*mut CMSampleBuffer, *mut NSError)> = &block;
            // SAFETY: the types are those of SCScreenshotManager.h.
            unsafe {
                let _: () = msg_send![
                    camera,
                    captureSampleBufferWithFilter: &*target.filter,
                    configuration: &*configuration,
                    completionHandler: block
                ];
            }
            asked += 1;
        }
    }
    let mut pictures: Vec<Option<Picture>> = targets.iter().map(|_| None).collect();
    for _ in 0..asked {
        let Ok((at, picture)) = received.recv_timeout(Duration::from_secs(3)) else {
            break;
        };
        pictures[at] = picture;
    }
    let sources = targets
        .into_iter()
        .zip(pictures)
        .map(|(target, preview)| Source {
            id: target.id,
            kind: target.kind,
            title: target.title,
            preview,
            system_asks: false,
        });
    Ok(sources.collect())
}

type End = Arc<Mutex<Option<OnEnd>>>;

fn end(on_end: &End, problem: Problem) {
    let on_end = on_end.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(on_end) = on_end {
        on_end(problem);
    }
}

struct Hearer {
    wish: Wish,
    show_cursor: bool,
    on_end: End,
    /// Only the queue uses these.
    on_picture: RefCell<OnPicture>,
    size: RefCell<(u32, u32)>,
}

define_class!(
    // SAFETY: nothing is asked of those that inherit from NSObject, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Hearer]
    struct Delegate;

    // The functions of SCStreamOutput and SCStreamDelegate. The system asks whether they are there.
    impl Delegate {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn hear(&self, stream: &AnyObject, sample: &CMSampleBuffer, kind: isize) {
            if kind == 0 {
                self.pass_on(stream, sample);
            }
        }

        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _: &AnyObject, error: Option<&NSError>) {
            end(&self.ivars().on_end, problem(error));
        }
    }
);

impl Delegate {
    fn new(hearer: Hearer) -> Retained<Self> {
        // The protocols are only known once the framework is loaded.
        static NAMED: Once = Once::new();
        NAMED.call_once(|| {
            for name in [c"SCStreamOutput", c"SCStreamDelegate"] {
                if let Some(protocol) = AnyProtocol::get(name) {
                    let class = std::ptr::from_ref(Self::class()).cast_mut();
                    // SAFETY: the class has the functions, or they are optional.
                    unsafe { class_addProtocol(class, protocol) };
                }
            }
        });
        let this = Self::alloc().set_ivars(hearer);
        // SAFETY: that is how an NSObject begins.
        unsafe { msg_send![super(this), init] }
    }

    fn pass_on(&self, stream: &AnyObject, sample: &CMSampleBuffer) {
        let hearer = self.ivars();
        let place = place(sample);
        let Some(picture) = pixels::read(sample, place.map(|(part, _)| part)) else {
            return;
        };
        if let Ok(mut on_picture) = hearer.on_picture.try_borrow_mut() {
            on_picture(picture);
        }
        // After a window has changed its size, the picture has to change its own.
        if let Some((_, whole)) = place
            && whole.0 > 0
            && whole.1 > 0
        {
            let wanted = hearer.wish.fit(whole.0, whole.1);
            let mut size = hearer.size.borrow_mut();
            if *size != wanted
                && let Ok(new) = configuration(wanted, hearer.wish, hearer.show_cursor)
            {
                *size = wanted;
                let none: Option<&DynBlock<dyn Fn(*mut NSError)>> = None;
                // SAFETY: the types are those of SCStream.h.
                unsafe {
                    let _: () = msg_send![
                        stream,
                        updateConfiguration: &*new,
                        completionHandler: none
                    ];
                }
            }
        }
    }
}

/// The part of a picture that the window fills, in pixels, and how large the window is itself.
fn place(sample: &CMSampleBuffer) -> Option<(CGRect, (u32, u32))> {
    let kit = kit().ok()?;
    // SAFETY: the attachments are a list of dictionaries with strings as keys, and each value is
    // checked for its kind.
    unsafe {
        let list = sample.sample_attachments_array(false)?;
        let list =
            &*std::ptr::from_ref(&*list).cast::<NSArray<NSDictionary<NSString, AnyObject>>>();
        let notes = list.firstObject()?;
        let number = |name: &NSString| {
            let value = notes.objectForKey(name)?.downcast::<NSNumber>().ok()?;
            Some(value.doubleValue()).filter(|value| value.is_finite() && *value > 0.0)
        };
        let (scale, content_scale) = (number(&kit.scale)?, number(&kit.content_scale)?);
        let content = notes
            .objectForKey(&kit.content)?
            .downcast::<NSDictionary>()
            .ok()?;
        let content = &*std::ptr::from_ref(&*content).cast::<CFDictionary>();
        let mut part = CGRect::ZERO;
        if !CGRectMakeWithDictionaryRepresentation(Some(content), &mut part) {
            return None;
        }
        let whole = pixels(part.size, scale / content_scale);
        let times = |value: f64| value * scale;
        let part = CGRect {
            origin: CGPoint {
                x: times(part.origin.x),
                y: times(part.origin.y),
            },
            size: CGSize {
                width: times(part.size.width),
                height: times(part.size.height),
            },
        };
        Some((part, whole))
    }
}

struct Stream {
    stream: Retained<AnyObject>,
    delegate: Retained<Delegate>,
    queue: DispatchRetained<DispatchQueue>,
    /// Looks whether the window or screen is still there. macOS does not always say.
    watch: Option<Repeat>,
}

// SAFETY: a stream may be used on any thread, and the delegate is only used by the queue.
unsafe impl Send for Stream {}

/// Calls a function of the stream that answers later, and waits for that.
///
/// Safety: `call` must hand the block to a function that takes such a block and calls it once.
unsafe fn wait(call: impl FnOnce(&DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), Problem> {
    let (sender, receiver) = channel();
    let block = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: it is null or an object.
        let error = unsafe { error.as_ref() };
        let _ = sender.send(error.map_or(Ok(()), |error| Err(problem(Some(error)))));
    });
    call(&block);
    receiver
        .recv_timeout(PATIENCE)
        .map_err(|_| failed("the system does not answer"))?
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.watch = None;
        // That it stops is no news.
        let on_end = &self.delegate.ivars().on_end;
        on_end.lock().unwrap_or_else(PoisonError::into_inner).take();
        // SAFETY: the types are those of SCStream.h. The last waits for a picture that is under way.
        unsafe {
            let _ = wait(|block| msg_send![&*self.stream, stopCaptureWithCompletionHandler: block]);
        }
        self.queue.exec_sync(|| {});
    }
}

pub fn open(
    id: &str,
    wish: Wish,
    show_cursor: bool,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Option<SourceKind>, Running), Problem> {
    let mut targets = targets()?.into_iter();
    let target = targets
        .find(|target| target.id == id)
        .ok_or(Problem::NotFound)?;
    let size = wish.fit(target.size.0, target.size.1);
    let configuration = configuration(size, wish, show_cursor)?;
    let on_end: End = Arc::new(Mutex::new(Some(on_end)));
    let delegate = Delegate::new(Hearer {
        wish,
        show_cursor,
        on_end: on_end.clone(),
        on_picture: RefCell::new(on_picture),
        size: RefCell::new(size),
    });
    let queue = DispatchQueue::new("Screen", None);
    let class = class(c"SCStream")?;
    // SAFETY: the types are those of SCStream.h, and 0 stands for pictures of the screen. The
    // stream does not keep the delegate, but this does.
    let mut stream = unsafe {
        let new: Allocated<AnyObject> = msg_send![class, alloc];
        let stream: Retained<AnyObject> = msg_send![
            new,
            initWithFilter: &*target.filter,
            configuration: &*configuration,
            delegate: &*delegate
        ];
        let queue_address: *const c_void = std::ptr::from_ref::<DispatchQueue>(&queue).cast();
        let queue_object = &*queue_address.cast::<AnyObject>();
        let mut error: *mut NSError = std::ptr::null_mut();
        let is_added: bool = msg_send![
            &*stream,
            addStreamOutput: &*delegate,
            type: 0isize,
            sampleHandlerQueue: queue_object,
            error: &mut error
        ];
        if !is_added {
            return Err(problem(error.as_ref()));
        }
        wait(|block| msg_send![&*stream, startCaptureWithCompletionHandler: block])?;
        Stream {
            stream,
            delegate,
            queue,
            watch: None,
        }
    };
    let (kind, number) = (target.kind, target.number);
    stream.watch = Some(Repeat::new("Screen", 1.0, move |_| {
        let is_there = match kind {
            SourceKind::Screen => CGDisplayIsOnline(number),
            SourceKind::Window => {
                let only = CGWindowListOption::OptionIncludingWindow;
                CGWindowListCopyWindowInfo(only, number).is_none_or(|list| list.count() > 0)
            }
        };
        if !is_there {
            end(&on_end, Problem::NotFound);
        }
        is_there
    })?);
    Ok((Some(kind), Box::new(stream)))
}
