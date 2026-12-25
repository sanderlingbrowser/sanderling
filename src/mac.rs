//! What a program on a Mac has that others do not: a menu bar, and links that come as events.

use std::cell::RefCell;
use std::ffi::CStr;

use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSArray, NSString, NSURL};
use servo::EventLoopWaker;
use url::Url;

#[derive(Default)]
struct Links {
    links: Vec<Url>,
    waker: Option<Box<dyn EventLoopWaker>>,
}

thread_local! {
    /// Links that the system has handed over, for the main thread.
    static LINKS: RefCell<Links> = RefCell::default();
}

/// Has the system hand over links and files that Sanderling is to open. Call this between making
/// the event loop and running it.
pub fn watch_links(waker: Box<dyn EventLoopWaker>) {
    LINKS.with_borrow_mut(|links| links.waker = Some(waker));
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    // SAFETY: the event loop keeps its delegate for as long as it lives.
    let Some(delegate) = (unsafe { app.delegate() }) else {
        return;
    };
    // winit needs the delegate to be its own, which does not know about links.
    const TYPES: &CStr = c"v@:@@";
    let function: extern "C" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>) = open_links;
    // SAFETY: the delegate is an object, so it has a class. The function takes what the system
    // passes for this name, as `TYPES` says. It is only called on the main thread.
    unsafe {
        let object: &AnyObject = &*Retained::as_ptr(&delegate).cast();
        let class: *const AnyClass = object.class();
        class_addMethod(
            class.cast_mut().cast(),
            sel!(application:openURLs:).as_ptr(),
            Some(std::mem::transmute::<
                extern "C" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>),
                Imp,
            >(function)),
            TYPES.as_ptr(),
        );
    }
    // The system asks what a delegate can do when it is set.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
}

extern "C" fn open_links(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    LINKS.with_borrow_mut(|links| {
        for url in urls {
            // SAFETY: this only reads the address.
            let text = unsafe { url.absoluteString() };
            let url = text.and_then(|text| Url::parse(&text.to_string()).ok());
            // Other programs may not run scripts in pages.
            links
                .links
                .extend(url.filter(|url| matches!(url.scheme(), "http" | "https" | "file")));
        }
        if let Some(waker) = &links.waker {
            waker.wake();
        }
    });
}

/// The first link that has come, if it was what started the program.
pub fn take_first_link() -> Option<Url> {
    LINKS.with_borrow_mut(|links| (!links.links.is_empty()).then(|| links.links.remove(0)))
}

/// The links that have come since the last call.
pub fn take_links() -> Vec<Url> {
    LINKS.with_borrow_mut(|links| std::mem::take(&mut links.links))
}

/// Adds the menu for the window to the one that winit makes, which has Hide and Quit. Editing is
/// not in a menu, because its keys would then not reach pages.
pub fn add_window_menu() {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    // SAFETY: both only read or make objects on the main thread.
    let Some(bar) = (unsafe { app.mainMenu() }) else {
        return;
    };
    let command = NSEventModifierFlags::NSEventModifierFlagCommand;
    let control = NSEventModifierFlags::NSEventModifierFlagControl;
    let menu = NSMenu::new(main_thread);
    // SAFETY: `NSMenu` has this method, which takes a string.
    let _: () = unsafe { msg_send![&menu, setTitle: &*NSString::from_str("Window")] };
    for (title, action, key, modifiers) in [
        ("Minimize", sel!(performMiniaturize:), "m", command),
        ("Zoom", sel!(performZoom:), "", command),
        (
            "Enter Full Screen",
            sel!(toggleFullScreen:),
            "f",
            command | control,
        ),
    ] {
        // SAFETY: windows have these methods, and the system finds the one that is in front.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                main_thread.alloc(),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        item.setKeyEquivalentModifierMask(modifiers);
        menu.addItem(&item);
    }
    let item = NSMenuItem::new(main_thread);
    item.setSubmenu(Some(&menu));
    bar.addItem(&item);
    // SAFETY: the menu is in the menu bar. The system adds the open windows to it.
    unsafe { app.setWindowsMenu(Some(&menu)) };
}
