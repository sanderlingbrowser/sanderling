//! What a program on a Mac has that others do not: a menu bar, and links that come as events.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::ptr;
use std::rc::Weak;
use std::time::{Duration, Instant};

use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSArray, NSString, NSURL};
use servo::EventLoopWaker;
use url::Url;

use crate::browser::windows::Windows;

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

/// One tab, as AppleScript sees it.
#[derive(serde::Deserialize, serde::Serialize)]
struct ScriptTab {
    url: String,
    title: String,
}

/// One window, as AppleScript sees it.
#[derive(serde::Deserialize, serde::Serialize)]
struct ScriptWindow {
    /// The index of the active tab, from zero.
    active: usize,
    tabs: Vec<ScriptTab>,
}

#[derive(Default)]
struct ScriptState {
    /// The open windows. A weak reference, so the handler keeps none of them alive.
    source: Option<Weak<Windows>>,
    /// The ids from front to back, so that switching windows keeps their order.
    order: Vec<u64>,
}

thread_local! {
    static SCRIPT_STATE: RefCell<ScriptState> = RefCell::default();
    /// Since when a private window of another process is in front of the normal windows.
    static PRIVATE_IN_FRONT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// How long the system may still call this program active after a private window has come to the
/// front.
const SWITCHING: Duration = Duration::from_secs(1);
/// A `data:` address can have many megabytes, and every question copies all addresses.
const LONGEST_ADDRESS: usize = 8 * 1024;

/// Hands the normal windows to the AppleScript handler.
pub fn set_script_source(windows: Weak<Windows>) {
    SCRIPT_STATE.with_borrow_mut(|state| {
        state.source = Some(windows);
        state.order.clear();
    });
}

fn clean_url(mut url: Url) -> String {
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let mut address = url.to_string();
    // An address is ASCII only, so this never cuts a letter in two.
    address.truncate(LONGEST_ADDRESS);
    address
}

fn script_windows() -> Vec<ScriptWindow> {
    let Some(windows) =
        SCRIPT_STATE.with_borrow(|state| state.source.as_ref().and_then(Weak::upgrade))
    else {
        return Vec::new();
    };
    let current = windows.current();
    let mut remaining = windows.list();
    let mut ordered = Vec::with_capacity(remaining.len());
    if let Some(index) = remaining.iter().position(|(id, _)| *id == current) {
        ordered.push(remaining.remove(index));
    }
    let previous = SCRIPT_STATE.with_borrow_mut(|state| std::mem::take(&mut state.order));
    for id in previous {
        if id == current {
            continue;
        }
        if let Some(index) = remaining.iter().position(|(other, _)| *other == id) {
            ordered.push(remaining.remove(index));
        }
    }
    ordered.append(&mut remaining);
    let order = ordered.iter().map(|(id, _)| *id).collect();
    SCRIPT_STATE.with_borrow_mut(|state| state.order = order);
    ordered
        .into_iter()
        .map(|(_, tabs)| ScriptWindow {
            active: tabs.active_index(),
            tabs: tabs
                .addresses()
                .into_iter()
                .map(|(url, title)| ScriptTab {
                    url: url.map_or_else(String::new, clean_url),
                    title,
                })
                .collect(),
        })
        .collect()
}

/// The normal windows and tabs as JSON, for the private process.
pub fn script_snapshot() -> String {
    serde_json::to_string(&script_windows()).unwrap_or_else(|_| "[]".into())
}

/// Whether AppleScript may see no window now.
pub fn scripting_blocked() -> bool {
    is_private_in_front(PRIVATE_IN_FRONT.get(), Instant::now(), app_is_active())
}

/// Who switches to and fro quickly can be back here before the message of the private window is. So
/// that message counts for no longer than a moment while this program is active.
fn is_private_in_front(since: Option<Instant>, now: Instant, is_active: bool) -> bool {
    since.is_some_and(|since| !is_active || now.duration_since(since) < SWITCHING)
}

/// A private window came to the front.
pub fn set_private_window_in_front() {
    PRIVATE_IN_FRONT.set(Some(Instant::now()));
}

/// A normal window came to the front, or the private process ended.
pub fn clear_private_window_in_front() {
    PRIVATE_IN_FRONT.set(None);
}

type DescType = u32;
type OSErr = i16;
type Size = isize;
type Boolean = u8;
type Long = i64;
type AppleEvent = AEDesc;

/// The Carbon structure is packed to two bytes on 64-bit Macs.
#[repr(C, packed(2))]
#[derive(Clone, Copy)]
struct AEDesc {
    descriptor_type: DescType,
    data_handle: *mut c_void,
}

const OPAQUE_AE_DATA: Encoding = Encoding::Struct("OpaqueAEDataStorageType", &[]);
const AEDESC_ENCODING: Encoding = Encoding::Struct(
    "AEDesc",
    &[
        u32::ENCODING,
        Encoding::Pointer(&Encoding::Pointer(&OPAQUE_AE_DATA)),
    ],
);

// SAFETY: matches `@encode(AEDesc)` from Carbon headers:
// `{AEDesc=I^^{OpaqueAEDataStorageType}}`.
unsafe impl Encode for AEDesc {
    const ENCODING: Encoding = AEDESC_ENCODING;
}

// SAFETY: matches `@encode(AEDesc *)`.
unsafe impl RefEncode for AEDesc {
    const ENCODING_REF: Encoding = Encoding::Pointer(&AEDESC_ENCODING);
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn AEGetParamDesc(
        event: *const AppleEvent,
        key: DescType,
        desired_type: DescType,
        result: *mut AEDesc,
    ) -> OSErr;
    fn AEPutParamDesc(event: *mut AppleEvent, key: DescType, desc: *const AEDesc) -> OSErr;
    fn AECreateDesc(
        type_code: DescType,
        data: *const c_void,
        size: Size,
        result: *mut AEDesc,
    ) -> OSErr;
    fn AEDisposeDesc(desc: *mut AEDesc) -> OSErr;
    fn AEGetDescDataSize(desc: *const AEDesc) -> Size;
    fn AEGetDescData(desc: *const AEDesc, data: *mut c_void, maximum: Size) -> OSErr;
    fn AECreateList(
        factoring: *const c_void,
        factored_size: Size,
        is_record: Boolean,
        result: *mut AEDesc,
    ) -> OSErr;
    fn AECountItems(list: *const AEDesc, count: *mut Long) -> OSErr;
    fn AEPutDesc(list: *mut AEDesc, index: Long, desc: *const AEDesc) -> OSErr;
    fn CreateObjSpecifier(
        desired_class: DescType,
        container: *mut AEDesc,
        key_form: DescType,
        key_data: *mut AEDesc,
        dispose_inputs: Boolean,
        specifier: *mut AEDesc,
    ) -> OSErr;
}

const fn fourcc(bytes: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*bytes)
}

const CORE_EVENT: DescType = fourcc(b"core");
const GET_DATA_EVENT: DescType = fourcc(b"getd");
const COUNT_ELEMENTS_EVENT: DescType = fourcc(b"cnte");
const DO_EXISTS_EVENT: DescType = fourcc(b"doex");
const KEY_ERROR_NUMBER: DescType = fourcc(b"errn");
const KEY_ERROR_STRING: DescType = fourcc(b"errs");
const ERROR_NO_SUCH_OBJECT: i32 = -1728;
const TYPE_OBJECT_SPECIFIER: DescType = fourcc(b"obj ");
const TYPE_NULL: DescType = fourcc(b"null");
const TYPE_BOOLEAN: DescType = fourcc(b"bool");
const TYPE_SINT32: DescType = fourcc(b"long");
const TYPE_ABSOLUTE_ORDINAL: DescType = fourcc(b"abso");
const TYPE_UTF8_TEXT: DescType = fourcc(b"utf8");
const DESIRED_CLASS: DescType = fourcc(b"want");
const CONTAINER: DescType = fourcc(b"from");
const KEY_FORM: DescType = fourcc(b"form");
const KEY_DATA: DescType = fourcc(b"seld");
const KEY_OBJECT_CLASS: DescType = fourcc(b"kocl");
const DIRECT_OBJECT: DescType = fourcc(b"----");
const RESULT: DescType = fourcc(b"----");
const WILD_CARD: DescType = fourcc(b"****");
const FORM_ABSOLUTE_POSITION: DescType = fourcc(b"indx");
const FORM_PROPERTY_ID: DescType = fourcc(b"prop");
const ALL: DescType = fourcc(b"all ");
const MAX_SPECIFIER_DEPTH: u8 = 16;
const CLASS_WINDOW: DescType = fourcc(b"cwin");
const CLASS_TAB: DescType = fourcc(b"CrTb");
const CLASS_COBJECT: DescType = fourcc(b"cobj");
const CLASS_APPLICATION: DescType = fourcc(b"capp");
const PROP_ACTIVE_TAB: DescType = fourcc(b"acTa");
const PROP_URL: DescType = fourcc(b"URL ");
const PROP_TITLE: DescType = fourcc(b"pnam");
const PROP_CLASS: DescType = fourcc(b"pcls");
const PROP_PROPERTIES: DescType = fourcc(b"pALL");
const TYPE_TYPE: DescType = fourcc(b"type");

/// Owns an `AEDesc` and disposes of it when it goes.
struct Desc(AEDesc);

impl Desc {
    fn kind(&self) -> DescType {
        // SAFETY: the descriptor type is at the start of the packed structure.
        unsafe { ptr::read_unaligned(ptr::addr_of!(self.0.descriptor_type)) }
    }

    fn null() -> Self {
        Self(AEDesc {
            descriptor_type: TYPE_NULL,
            data_handle: ptr::null_mut(),
        })
    }

    fn create(kind: DescType, bytes: &[u8]) -> Option<Self> {
        let mut desc = Self::null();
        // SAFETY: `desc` is a writable descriptor and `bytes` stays alive for the call.
        let status = unsafe {
            AECreateDesc(
                kind,
                bytes.as_ptr().cast(),
                bytes.len() as Size,
                &mut desc.0,
            )
        };
        (status == 0).then_some(desc)
    }

    fn string(text: &str) -> Self {
        Self::create(TYPE_UTF8_TEXT, text.as_bytes()).unwrap_or_else(Self::null)
    }

    fn int(value: i32) -> Self {
        Self::create(TYPE_SINT32, &value.to_ne_bytes()).unwrap_or_else(Self::null)
    }

    fn boolean(value: bool) -> Self {
        Self::create(TYPE_BOOLEAN, &[u8::from(value)]).unwrap_or_else(Self::null)
    }

    fn type_code(code: DescType) -> Self {
        Self::create(TYPE_TYPE, &code.to_ne_bytes()).unwrap_or_else(Self::null)
    }

    fn list() -> Self {
        let mut desc = Self::null();
        // SAFETY: `desc` is writable and no factoring is needed.
        let status = unsafe { AECreateList(ptr::null(), 0, 0, &mut desc.0) };
        if status == 0 { desc } else { Self::null() }
    }

    fn record() -> Self {
        let mut desc = Self::null();
        // SAFETY: `desc` is writable and no factoring is needed.
        let status = unsafe { AECreateList(ptr::null(), 0, 1, &mut desc.0) };
        if status == 0 { desc } else { Self::null() }
    }

    fn push(&mut self, item: &Desc) {
        let mut count: Long = 0;
        // SAFETY: both descriptors belong to this call.
        let status = unsafe { AECountItems(&self.0, &mut count) };
        if status == 0 {
            // SAFETY: the list is ours and the item is alive for the call.
            unsafe {
                AEPutDesc(&mut self.0, count + 1, &item.0);
            }
        }
    }

    fn put(&mut self, key: DescType, desc: &Desc) {
        // SAFETY: `self` is a record and both descriptors are alive for the call.
        unsafe {
            let _ = AEPutParamDesc(&mut self.0, key, &desc.0);
        }
    }

    fn param(desc: *const AEDesc, key: DescType) -> Option<Self> {
        let mut out = Self::null();
        // SAFETY: the caller passes a valid descriptor and the result owns its copy.
        let status = unsafe { AEGetParamDesc(desc, key, WILD_CARD, &mut out.0) };
        (status == 0).then_some(out)
    }

    fn key(&self, key: DescType) -> Option<Self> {
        Self::param(&self.0, key)
    }

    fn data(&self) -> Vec<u8> {
        // SAFETY: the descriptor is alive for both calls.
        let size = unsafe { AEGetDescDataSize(&self.0) };
        if size <= 0 {
            return Vec::new();
        }
        let mut bytes = vec![0u8; size as usize];
        // SAFETY: the buffer is large enough for the data.
        let status = unsafe { AEGetDescData(&self.0, bytes.as_mut_ptr().cast(), size) };
        if status == 0 { bytes } else { Vec::new() }
    }

    fn u32(&self) -> Option<u32> {
        let bytes: [u8; 4] = self.data().try_into().ok()?;
        Some(u32::from_ne_bytes(bytes))
    }

    fn i32(&self) -> Option<i32> {
        let bytes: [u8; 4] = self.data().try_into().ok()?;
        Some(i32::from_ne_bytes(bytes))
    }

    fn is_all(&self) -> bool {
        self.kind() == TYPE_ABSOLUTE_ORDINAL && self.u32() == Some(ALL)
    }
}

impl Drop for Desc {
    fn drop(&mut self) {
        // SAFETY: this descriptor was created by an Apple event function.
        unsafe {
            AEDisposeDesc(&mut self.0);
        }
    }
}

fn specifier(want: DescType, container: Option<&Desc>, form: DescType, key: &Desc) -> Desc {
    let null = Desc::null();
    let container = container.unwrap_or(&null);
    let mut out = Desc::null();
    // SAFETY: `CreateObjSpecifier` copies what it needs when `dispose_inputs` is false.
    let status = unsafe {
        CreateObjSpecifier(
            want,
            (&container.0 as *const AEDesc).cast_mut(),
            form,
            (&key.0 as *const AEDesc).cast_mut(),
            0,
            &mut out.0,
        )
    };
    if status == 0 { out } else { Desc::null() }
}

fn window_specifier(index: i32) -> Desc {
    specifier(
        CLASS_WINDOW,
        None,
        FORM_ABSOLUTE_POSITION,
        &Desc::int(index),
    )
}

fn tab_specifier(window: i32, tab: i32) -> Desc {
    let container = window_specifier(window);
    specifier(
        CLASS_TAB,
        Some(&container),
        FORM_ABSOLUTE_POSITION,
        &Desc::int(tab),
    )
}

fn index_of(value: i32, len: usize) -> Option<usize> {
    if value > 0 {
        let index = usize::try_from(value).ok()?;
        if index <= len { Some(index - 1) } else { None }
    } else if value < 0 {
        let back = usize::try_from(value.unsigned_abs()).ok()?;
        if back <= len { Some(len - back) } else { None }
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScriptItem {
    Window(usize),
    Tab { window: usize, tab: usize },
}

#[derive(Debug, PartialEq, Eq)]
enum Resolved {
    One(ScriptItem),
    Many(Vec<ScriptItem>),
}

fn resolve_items(spec: &Desc, windows: &[ScriptWindow], depth: u8) -> Option<Resolved> {
    if depth == 0 || spec.kind() != TYPE_OBJECT_SPECIFIER {
        return None;
    }
    let want = spec.key(DESIRED_CLASS)?.u32()?;
    let form = spec.key(KEY_FORM)?.u32()?;
    let key = spec.key(KEY_DATA)?;
    let container = spec.key(CONTAINER)?;
    match (want, form) {
        (CLASS_WINDOW, FORM_ABSOLUTE_POSITION) => {
            if key.is_all() {
                Some(Resolved::Many(
                    (0..windows.len()).map(ScriptItem::Window).collect(),
                ))
            } else {
                let index = index_of(key.i32()?, windows.len())?;
                Some(Resolved::One(ScriptItem::Window(index)))
            }
        }
        (CLASS_COBJECT, FORM_ABSOLUTE_POSITION) => {
            match resolve_items(&container, windows, depth - 1)? {
                Resolved::Many(items) => {
                    let index = index_of(key.i32()?, items.len())?;
                    Some(Resolved::One(items[index]))
                }
                Resolved::One(_) => None,
            }
        }
        (CLASS_TAB, FORM_ABSOLUTE_POSITION) => {
            match resolve_items(&container, windows, depth - 1)? {
                Resolved::One(ScriptItem::Window(window)) => {
                    if key.is_all() {
                        Some(Resolved::Many(
                            (0..windows[window].tabs.len())
                                .map(|tab| ScriptItem::Tab { window, tab })
                                .collect(),
                        ))
                    } else {
                        let tab = index_of(key.i32()?, windows[window].tabs.len())?;
                        Some(Resolved::One(ScriptItem::Tab { window, tab }))
                    }
                }
                Resolved::Many(items) => {
                    let mut window_ids = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            ScriptItem::Window(window) => window_ids.push(window),
                            ScriptItem::Tab { .. } => return None,
                        }
                    }
                    if key.is_all() {
                        let mut out = Vec::new();
                        for window in window_ids {
                            for tab in 0..windows[window].tabs.len() {
                                out.push(ScriptItem::Tab { window, tab });
                            }
                        }
                        Some(Resolved::Many(out))
                    } else {
                        let index = key.i32()?;
                        let mut out = Vec::new();
                        for window in window_ids {
                            if let Some(tab) = index_of(index, windows[window].tabs.len()) {
                                out.push(ScriptItem::Tab { window, tab });
                            }
                        }
                        Some(Resolved::Many(out))
                    }
                }
                Resolved::One(ScriptItem::Tab { .. }) => None,
            }
        }
        (FORM_PROPERTY_ID, FORM_PROPERTY_ID) => {
            if key.u32()? != PROP_ACTIVE_TAB {
                return None;
            }
            match resolve_items(&container, windows, depth - 1)? {
                Resolved::One(ScriptItem::Window(window)) => {
                    let active = windows[window].active;
                    (active < windows[window].tabs.len()).then_some(Resolved::One(
                        ScriptItem::Tab {
                            window,
                            tab: active,
                        },
                    ))
                }
                Resolved::Many(items) => {
                    let mut out = Vec::new();
                    for item in items {
                        let ScriptItem::Window(window) = item else {
                            return None;
                        };
                        let active = windows[window].active;
                        if active < windows[window].tabs.len() {
                            out.push(ScriptItem::Tab {
                                window,
                                tab: active,
                            });
                        }
                    }
                    Some(Resolved::Many(out))
                }
                Resolved::One(ScriptItem::Tab { .. }) => None,
            }
        }
        _ => None,
    }
}

fn item_specifier(item: ScriptItem) -> Desc {
    match item {
        ScriptItem::Window(window) => window_specifier(window as i32 + 1),
        ScriptItem::Tab { window, tab } => tab_specifier(window as i32 + 1, tab as i32 + 1),
    }
}

fn resolved_specifier(resolved: Resolved) -> Desc {
    match resolved {
        Resolved::One(item) => item_specifier(item),
        Resolved::Many(items) => {
            let mut list = Desc::list();
            for item in items {
                list.push(&item_specifier(item));
            }
            list
        }
    }
}

fn evaluate_get(direct: &Desc, windows: &[ScriptWindow]) -> Result<Desc, ()> {
    if direct.kind() != TYPE_OBJECT_SPECIFIER {
        return Err(());
    }
    let want = direct
        .key(DESIRED_CLASS)
        .and_then(|desc| desc.u32())
        .ok_or(())?;
    let form = direct.key(KEY_FORM).and_then(|desc| desc.u32()).ok_or(())?;
    let key = direct.key(KEY_DATA).ok_or(())?;
    let container = direct.key(CONTAINER).ok_or(())?;
    match (want, form) {
        (FORM_PROPERTY_ID, FORM_PROPERTY_ID) => {
            let property = key.u32().ok_or(())?;
            match property {
                PROP_URL | PROP_TITLE => {
                    match resolve_items(&container, windows, MAX_SPECIFIER_DEPTH).ok_or(())? {
                        Resolved::One(ScriptItem::Tab { window, tab }) => {
                            let tab = &windows[window].tabs[tab];
                            let text = if property == PROP_URL {
                                &tab.url
                            } else {
                                &tab.title
                            };
                            Ok(Desc::string(text))
                        }
                        Resolved::Many(items) => {
                            let mut list = Desc::list();
                            for item in items {
                                let ScriptItem::Tab { window, tab } = item else {
                                    return Err(());
                                };
                                let tab = &windows[window].tabs[tab];
                                let text = if property == PROP_URL {
                                    &tab.url
                                } else {
                                    &tab.title
                                };
                                list.push(&Desc::string(text));
                            }
                            Ok(list)
                        }
                        Resolved::One(ScriptItem::Window(_)) => Err(()),
                    }
                }
                PROP_ACTIVE_TAB => {
                    let resolved = resolve_items(direct, windows, MAX_SPECIFIER_DEPTH).ok_or(())?;
                    Ok(resolved_specifier(resolved))
                }
                PROP_CLASS => {
                    if container.kind() == TYPE_NULL {
                        return Ok(Desc::type_code(CLASS_APPLICATION));
                    }
                    let resolved =
                        resolve_items(&container, windows, MAX_SPECIFIER_DEPTH).ok_or(())?;
                    Ok(class_result(resolved))
                }
                PROP_PROPERTIES => {
                    if container.kind() == TYPE_NULL {
                        return Ok(Desc::record());
                    }
                    let resolved =
                        resolve_items(&container, windows, MAX_SPECIFIER_DEPTH).ok_or(())?;
                    Ok(properties_result(resolved, windows))
                }
                _ => Err(()),
            }
        }
        (CLASS_WINDOW, FORM_ABSOLUTE_POSITION)
        | (CLASS_TAB, FORM_ABSOLUTE_POSITION)
        | (CLASS_COBJECT, FORM_ABSOLUTE_POSITION) => {
            let resolved = resolve_items(direct, windows, MAX_SPECIFIER_DEPTH).ok_or(())?;
            Ok(resolved_specifier(resolved))
        }
        _ => Err(()),
    }
}

fn class_code(item: ScriptItem) -> DescType {
    match item {
        ScriptItem::Window(_) => CLASS_WINDOW,
        ScriptItem::Tab { .. } => CLASS_TAB,
    }
}

fn class_result(resolved: Resolved) -> Desc {
    match resolved {
        Resolved::One(item) => Desc::type_code(class_code(item)),
        Resolved::Many(items) => {
            let mut list = Desc::list();
            for item in items {
                list.push(&Desc::type_code(class_code(item)));
            }
            list
        }
    }
}

fn tab_record(window: usize, tab: usize, windows: &[ScriptWindow]) -> Desc {
    let mut record = Desc::record();
    let tab = &windows[window].tabs[tab];
    record.put(PROP_CLASS, &Desc::type_code(CLASS_TAB));
    record.put(PROP_URL, &Desc::string(&tab.url));
    record.put(PROP_TITLE, &Desc::string(&tab.title));
    record
}

fn window_record(window: usize, windows: &[ScriptWindow]) -> Desc {
    let mut record = Desc::record();
    record.put(PROP_CLASS, &Desc::type_code(CLASS_WINDOW));
    let active = windows[window].active;
    if active < windows[window].tabs.len() {
        record.put(
            PROP_ACTIVE_TAB,
            &tab_specifier(window as i32 + 1, active as i32 + 1),
        );
    }
    record
}

fn properties_result(resolved: Resolved, windows: &[ScriptWindow]) -> Desc {
    match resolved {
        Resolved::One(ScriptItem::Window(window)) => window_record(window, windows),
        Resolved::One(ScriptItem::Tab { window, tab }) => tab_record(window, tab, windows),
        Resolved::Many(items) => {
            let mut list = Desc::list();
            for item in items {
                let record = match item {
                    ScriptItem::Window(window) => window_record(window, windows),
                    ScriptItem::Tab { window, tab } => tab_record(window, tab, windows),
                };
                list.push(&record);
            }
            list
        }
    }
}

fn evaluate_count(
    direct: Option<&Desc>,
    each: Option<&Desc>,
    windows: &[ScriptWindow],
) -> Result<Desc, ()> {
    let class = each.and_then(|desc| desc.u32()).ok_or(())?;
    let is_missing = direct.is_none_or(|desc| desc.kind() == TYPE_NULL);
    let count = match class {
        CLASS_WINDOW => {
            if is_missing {
                windows.len()
            } else {
                match resolve_items(direct.unwrap(), windows, MAX_SPECIFIER_DEPTH).ok_or(())? {
                    Resolved::One(ScriptItem::Window(_)) => 1,
                    Resolved::One(ScriptItem::Tab { .. }) => return Err(()),
                    Resolved::Many(items) => items
                        .iter()
                        .filter(|item| matches!(item, ScriptItem::Window(_)))
                        .count(),
                }
            }
        }
        CLASS_COBJECT => {
            if is_missing {
                return Err(());
            }
            match resolve_items(direct.unwrap(), windows, MAX_SPECIFIER_DEPTH).ok_or(())? {
                Resolved::One(_) => 1,
                Resolved::Many(items) => items.len(),
            }
        }
        CLASS_TAB => {
            if is_missing {
                windows.iter().map(|window| window.tabs.len()).sum()
            } else {
                match resolve_items(direct.unwrap(), windows, MAX_SPECIFIER_DEPTH).ok_or(())? {
                    Resolved::One(ScriptItem::Window(window)) => windows[window].tabs.len(),
                    Resolved::One(ScriptItem::Tab { .. }) => return Err(()),
                    Resolved::Many(items) => {
                        let mut total = 0;
                        for item in items {
                            let ScriptItem::Window(window) = item else {
                                return Err(());
                            };
                            total += windows[window].tabs.len();
                        }
                        total
                    }
                }
            }
        }
        _ => return Err(()),
    };
    Ok(Desc::int(count as i32))
}

fn evaluate_exists(direct: &Desc, windows: &[ScriptWindow]) -> Desc {
    if direct.kind() == TYPE_NULL {
        return Desc::boolean(true);
    }
    let exists = match resolve_items(direct, windows, MAX_SPECIFIER_DEPTH) {
        Some(Resolved::One(_)) => true,
        Some(Resolved::Many(items)) => !items.is_empty(),
        None => false,
    };
    Desc::boolean(exists)
}

fn is_collection_spec(spec: &Desc, depth: u8) -> bool {
    if depth == 0 || spec.kind() != TYPE_OBJECT_SPECIFIER {
        return false;
    }
    let want = spec.key(DESIRED_CLASS).and_then(|desc| desc.u32());
    let form = spec.key(KEY_FORM).and_then(|desc| desc.u32());
    let key = spec.key(KEY_DATA);
    if form == Some(FORM_ABSOLUTE_POSITION) && key.as_ref().is_some_and(Desc::is_all) {
        return true;
    }
    if want == Some(CLASS_TAB) && form == Some(FORM_ABSOLUTE_POSITION) {
        let Some(container) = spec.key(CONTAINER) else {
            return false;
        };
        return is_collection_spec(&container, depth - 1);
    }
    if want == Some(FORM_PROPERTY_ID)
        && form == Some(FORM_PROPERTY_ID)
        && key.and_then(|key| key.u32()) == Some(PROP_ACTIVE_TAB)
    {
        let Some(container) = spec.key(CONTAINER) else {
            return false;
        };
        return is_collection_spec(&container, depth - 1);
    }
    false
}

fn empty_get_result(direct: &Desc) -> Desc {
    if direct.kind() != TYPE_OBJECT_SPECIFIER {
        return Desc::null();
    }
    let Some(want) = direct.key(DESIRED_CLASS).and_then(|desc| desc.u32()) else {
        return Desc::null();
    };
    let Some(form) = direct.key(KEY_FORM).and_then(|desc| desc.u32()) else {
        return Desc::null();
    };
    let Some(key) = direct.key(KEY_DATA) else {
        return Desc::null();
    };
    let Some(container) = direct.key(CONTAINER) else {
        return Desc::null();
    };
    match (want, form) {
        (FORM_PROPERTY_ID, FORM_PROPERTY_ID) => match key.u32() {
            Some(PROP_URL | PROP_TITLE) => {
                if is_collection_spec(&container, MAX_SPECIFIER_DEPTH) {
                    Desc::list()
                } else {
                    Desc::string("")
                }
            }
            Some(PROP_ACTIVE_TAB) => {
                if is_collection_spec(&container, MAX_SPECIFIER_DEPTH) {
                    Desc::list()
                } else {
                    Desc::null()
                }
            }
            _ => Desc::null(),
        },
        (CLASS_WINDOW | CLASS_TAB | CLASS_COBJECT, FORM_ABSOLUTE_POSITION) if key.is_all() => {
            Desc::list()
        }
        _ => Desc::null(),
    }
}

fn app_is_active() -> bool {
    let Some(main_thread) = MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(main_thread);
    // SAFETY: only called on the main thread.
    unsafe { app.isActive() }
}

#[derive(Clone, Copy)]
enum EventKind {
    Get,
    Count,
    Exists,
}

fn put_error(reply: *mut AppleEvent, number: i32, message: &str) {
    let number = Desc::int(number);
    let message = Desc::string(message);
    // SAFETY: `reply` is a valid Apple event and the descriptors are alive for the calls.
    unsafe {
        let _ = AEPutParamDesc(reply, KEY_ERROR_NUMBER, &number.0);
        let _ = AEPutParamDesc(reply, KEY_ERROR_STRING, &message.0);
    }
}

unsafe fn answer_empty(event: *const AppleEvent, reply: *mut AppleEvent, kind: EventKind) {
    let direct = Desc::param(event, DIRECT_OBJECT);
    let result = match kind {
        EventKind::Count => Desc::int(0),
        EventKind::Exists => {
            Desc::boolean(direct.as_ref().is_some_and(|desc| desc.kind() == TYPE_NULL))
        }
        EventKind::Get => {
            let direct = direct.unwrap_or_else(Desc::null);
            empty_get_result(&direct)
        }
    };
    // SAFETY: `reply` is a valid Apple event and `result` is alive for the call.
    unsafe {
        let _ = AEPutParamDesc(reply, RESULT, &result.0);
    }
}

unsafe fn answer_with_windows(
    event: *const AppleEvent,
    reply: *mut AppleEvent,
    kind: EventKind,
    windows: &[ScriptWindow],
) -> OSErr {
    // SAFETY: the system passes valid event and reply descriptors for the call.
    let event = unsafe { &*event };
    let result = match kind {
        EventKind::Get => match Desc::param(event, DIRECT_OBJECT) {
            Some(direct) => evaluate_get(&direct, windows),
            None => Err(()),
        },
        EventKind::Count => {
            let direct = Desc::param(event, DIRECT_OBJECT);
            let each = Desc::param(event, KEY_OBJECT_CLASS);
            evaluate_count(direct.as_ref(), each.as_ref(), windows)
        }
        EventKind::Exists => Ok(match Desc::param(event, DIRECT_OBJECT) {
            Some(direct) => evaluate_exists(&direct, windows),
            None => Desc::boolean(false),
        }),
    };
    // SAFETY: `reply` is a valid Apple event and `result` is alive for the call.
    unsafe {
        match result {
            Ok(result) => {
                let status = AEPutParamDesc(reply, RESULT, &result.0);
                if status == 0 { 0 } else { status }
            }
            Err(()) => {
                put_error(reply, ERROR_NO_SUCH_OBJECT, "There is no such object.");
                0
            }
        }
    }
}

unsafe fn answer_forwarded(
    event: *const AppleEvent,
    reply: *mut AppleEvent,
    kind: EventKind,
) {
    let windows = crate::private::ask_script()
        .filter(|snapshot| !snapshot.is_empty())
        .and_then(|snapshot| serde_json::from_str::<Vec<ScriptWindow>>(&snapshot).ok());
    match windows {
        Some(windows) => {
            // SAFETY: the system passes valid event and reply descriptors for the call.
            let _ = unsafe { answer_with_windows(event, reply, kind, &windows) };
        }
        None => {
            // SAFETY: the system passes valid event and reply descriptors for the call.
            unsafe { answer_empty(event, reply, kind) };
        }
    }
}

unsafe fn answer_apple_event(
    event: *const AppleEvent,
    reply: *mut AppleEvent,
    kind: EventKind,
) -> OSErr {
    if scripting_blocked() {
        // SAFETY: the system passes valid event and reply descriptors for the call.
        unsafe { answer_empty(event, reply, kind) };
        return 0;
    }
    let windows = script_windows();
    // SAFETY: the system passes valid event and reply descriptors for the call.
    unsafe { answer_with_windows(event, reply, kind, &windows) }
}

extern "C" fn app_did_become_active(_: &AnyObject, _: Sel, _: &AnyObject) {
    // winit does not always pass activation on as a focused window event. The normal process
    // clears the private-front flag; the private process tells the browser it is in front.
    if crate::private::is_private() {
        crate::private::tell_front();
    } else {
        clear_private_window_in_front();
    }
}

extern "C" fn handle_scripting_event(_: &AnyObject, _: Sel, event: &AnyObject, reply: &AnyObject) {
    // SAFETY: `NSAppleEventManager` passes event and reply descriptors for this selector, and
    // their descriptors are alive for the call.
    unsafe {
        let event_id: DescType = msg_send![event, eventID];
        let event_desc: *const AEDesc = msg_send![event, aeDesc];
        let reply_desc: *const AEDesc = msg_send![reply, aeDesc];
        if event_desc.is_null() || reply_desc.is_null() {
            return;
        }
        let kind = if event_id == COUNT_ELEMENTS_EVENT {
            EventKind::Count
        } else if event_id == DO_EXISTS_EVENT {
            EventKind::Exists
        } else {
            EventKind::Get
        };
        if crate::private::is_private() {
            if app_is_active() || !crate::private::is_from_browser() {
                answer_empty(event_desc, reply_desc.cast_mut(), kind);
            } else {
                answer_forwarded(event_desc, reply_desc.cast_mut(), kind);
            }
        } else {
            let _ = answer_apple_event(event_desc, reply_desc.cast_mut(), kind);
        }
    }
}

/// Starts answering the standard read-only AppleScript requests. Call before the event loop runs.
pub fn watch_scripting() {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    // SAFETY: the event loop keeps its delegate for as long as it lives.
    let Some(delegate) = (unsafe { app.delegate() }) else {
        return;
    };
    // AppKit's scripting support replaces the Carbon handler for `core/getd` after activation.
    const TYPES: &CStr = c"v@:@@";
    const ACTIVE_TYPES: &CStr = c"v@:@";
    let function: extern "C" fn(&AnyObject, Sel, &AnyObject, &AnyObject) = handle_scripting_event;
    let became_active: extern "C" fn(&AnyObject, Sel, &AnyObject) = app_did_become_active;
    // SAFETY: the delegate is an object, so it has a class. The functions take what the system
    // passes for these names, as their types say. They are only called on the main thread.
    unsafe {
        let object: &AnyObject = &*Retained::as_ptr(&delegate).cast();
        let class: *const AnyClass = object.class();
        class_addMethod(
            class.cast_mut().cast(),
            sel!(handleScriptingEvent:withReplyEvent:).as_ptr(),
            Some(std::mem::transmute::<
                extern "C" fn(&AnyObject, Sel, &AnyObject, &AnyObject),
                Imp,
            >(function)),
            TYPES.as_ptr(),
        );
        class_addMethod(
            class.cast_mut().cast(),
            sel!(applicationDidBecomeActive:).as_ptr(),
            Some(std::mem::transmute::<
                extern "C" fn(&AnyObject, Sel, &AnyObject),
                Imp,
            >(became_active)),
            ACTIVE_TYPES.as_ptr(),
        );
        // Cocoa loads the sdef and installs its own handlers when an unhandled Apple event
        // arrives, so load its script suite registry before registering ours.
        let _: *mut AnyObject = msg_send![class!(NSScriptSuiteRegistry), sharedScriptSuiteRegistry];
        let manager: *mut AnyObject =
            msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let selector = sel!(handleScriptingEvent:withReplyEvent:);
        let _: () = msg_send![
            manager,
            setEventHandler: object,
            andSelector: selector,
            forEventClass: CORE_EVENT,
            andEventID: GET_DATA_EVENT
        ];
        let _: () = msg_send![
            manager,
            setEventHandler: object,
            andSelector: selector,
            forEventClass: CORE_EVENT,
            andEventID: COUNT_ELEMENTS_EVENT
        ];
        let _: () = msg_send![
            manager,
            setEventHandler: object,
            andSelector: selector,
            forEventClass: CORE_EVENT,
            andEventID: DO_EXISTS_EVENT
        ];
    }
    // The system asks what a delegate can do when it is set.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Desc {
        fn list_count(&self) -> usize {
            let mut count: Long = 0;
            // SAFETY: the descriptor is alive and `count` is writable for the call.
            let status = unsafe { AECountItems(&self.0, &mut count) };
            if status == 0 { count as usize } else { 0 }
        }
    }

    fn all_key() -> Desc {
        Desc::create(TYPE_ABSOLUTE_ORDINAL, &ALL.to_ne_bytes()).unwrap()
    }

    fn windows_all() -> Desc {
        specifier(CLASS_WINDOW, None, FORM_ABSOLUTE_POSITION, &all_key())
    }

    fn tabs_all(window: &Desc) -> Desc {
        specifier(CLASS_TAB, Some(window), FORM_ABSOLUTE_POSITION, &all_key())
    }

    fn property(key: DescType, container: &Desc) -> Desc {
        specifier(
            FORM_PROPERTY_ID,
            Some(container),
            FORM_PROPERTY_ID,
            &Desc::type_code(key),
        )
    }

    fn cobj(container: &Desc, index: i32) -> Desc {
        specifier(
            CLASS_COBJECT,
            Some(container),
            FORM_ABSOLUTE_POSITION,
            &Desc::int(index),
        )
    }

    fn fixture() -> Vec<ScriptWindow> {
        vec![
            ScriptWindow {
                active: 1,
                tabs: vec![
                    ScriptTab {
                        url: "https://a.example/".into(),
                        title: "A".into(),
                    },
                    ScriptTab {
                        url: "https://b.example/".into(),
                        title: "B".into(),
                    },
                ],
            },
            ScriptWindow {
                active: 0,
                tabs: vec![ScriptTab {
                    url: "https://c.example/".into(),
                    title: "C".into(),
                }],
            },
        ]
    }

    fn int(desc: &Desc) -> i32 {
        desc.i32().unwrap()
    }

    fn boolean(desc: &Desc) -> bool {
        assert_eq!(desc.kind(), TYPE_BOOLEAN);
        desc.data().first().copied() == Some(1)
    }

    fn text(desc: &Desc) -> String {
        String::from_utf8(desc.data()).unwrap()
    }

    fn type_of(desc: &Desc) -> DescType {
        assert_eq!(desc.kind(), TYPE_TYPE);
        desc.u32().unwrap()
    }

    #[test]
    fn absolute_indexes_handle_first_last_and_missing() {
        assert_eq!(index_of(1, 3), Some(0));
        assert_eq!(index_of(-1, 3), Some(2));
        assert_eq!(index_of(0, 3), None);
        assert_eq!(index_of(4, 3), None);
        assert_eq!(index_of(-4, 3), None);
    }

    #[test]
    fn urls_lose_username_and_password() {
        let url = Url::parse("https://user:pass@example.net/path?q=1").unwrap();
        assert_eq!(clean_url(url), "https://example.net/path?q=1");
    }

    #[test]
    fn very_long_addresses_are_cut() {
        let url = Url::parse(&format!("data:text/plain,{}", "ä".repeat(100_000))).unwrap();
        assert_eq!(clean_url(url).len(), LONGEST_ADDRESS);
    }

    #[test]
    fn a_late_message_of_a_private_window_does_not_hide_the_normal_ones_for_long() {
        let since = Instant::now();
        let soon = since + Duration::from_millis(100);
        let later = since + Duration::from_secs(2);
        assert!(!is_private_in_front(None, later, false));
        assert!(is_private_in_front(Some(since), soon, true));
        assert!(is_private_in_front(Some(since), soon, false));
        assert!(is_private_in_front(Some(since), later, false));
        assert!(!is_private_in_front(Some(since), later, true));
    }

    #[test]
    fn resolve_items_handles_indexes_and_collections() {
        let windows = fixture();
        let depth = MAX_SPECIFIER_DEPTH;
        assert_eq!(
            resolve_items(&window_specifier(1), &windows, depth),
            Some(Resolved::One(ScriptItem::Window(0)))
        );
        assert_eq!(
            resolve_items(&window_specifier(-1), &windows, depth),
            Some(Resolved::One(ScriptItem::Window(1)))
        );
        assert_eq!(
            resolve_items(&tab_specifier(1, 1), &windows, depth),
            Some(Resolved::One(ScriptItem::Tab { window: 0, tab: 0 }))
        );
        assert_eq!(
            resolve_items(&tab_specifier(1, -1), &windows, depth),
            Some(Resolved::One(ScriptItem::Tab { window: 0, tab: 1 }))
        );
        assert_eq!(
            resolve_items(&windows_all(), &windows, depth),
            Some(Resolved::Many(vec![
                ScriptItem::Window(0),
                ScriptItem::Window(1),
            ]))
        );
        assert_eq!(
            resolve_items(&cobj(&windows_all(), 1), &windows, depth),
            Some(Resolved::One(ScriptItem::Window(0)))
        );
        assert_eq!(
            resolve_items(&cobj(&windows_all(), -1), &windows, depth),
            Some(Resolved::One(ScriptItem::Window(1)))
        );
        assert_eq!(
            resolve_items(&tabs_all(&windows_all()), &windows, depth),
            Some(Resolved::Many(vec![
                ScriptItem::Tab { window: 0, tab: 0 },
                ScriptItem::Tab { window: 0, tab: 1 },
                ScriptItem::Tab { window: 1, tab: 0 },
            ]))
        );
        assert_eq!(
            resolve_items(&property(PROP_ACTIVE_TAB, &windows_all()), &windows, depth),
            Some(Resolved::Many(vec![
                ScriptItem::Tab { window: 0, tab: 1 },
                ScriptItem::Tab { window: 1, tab: 0 },
            ]))
        );
        assert_eq!(resolve_items(&window_specifier(3), &windows, depth), None);
        assert_eq!(resolve_items(&tab_specifier(1, 3), &windows, depth), None);
        assert_eq!(
            resolve_items(&cobj(&windows_all(), 0), &windows, depth),
            None
        );
        assert_eq!(resolve_items(&Desc::null(), &windows, depth), None);
    }

    #[test]
    fn specifier_depth_is_capped() {
        let windows = fixture();
        assert_eq!(resolve_items(&window_specifier(1), &windows, 0), None);
        assert!(!is_collection_spec(&windows_all(), 0));
        let mut deep = windows_all();
        for _ in 0..(MAX_SPECIFIER_DEPTH as usize + 4) {
            deep = property(PROP_ACTIVE_TAB, &deep);
        }
        assert_eq!(resolve_items(&deep, &windows, MAX_SPECIFIER_DEPTH), None);
        assert!(!is_collection_spec(&deep, MAX_SPECIFIER_DEPTH));
        let mut short = windows_all();
        for _ in 0..3 {
            short = property(PROP_ACTIVE_TAB, &short);
        }
        assert!(is_collection_spec(&short, MAX_SPECIFIER_DEPTH));
    }

    #[test]
    fn evaluate_get_reads_tabs_and_collections() {
        let windows = fixture();
        let active = property(PROP_ACTIVE_TAB, &window_specifier(1));
        let url = evaluate_get(&property(PROP_URL, &active), &windows).unwrap();
        assert_eq!(text(&url), "https://b.example/");
        let title = evaluate_get(&property(PROP_TITLE, &active), &windows).unwrap();
        assert_eq!(text(&title), "B");
        let last = evaluate_get(&property(PROP_URL, &tab_specifier(2, -1)), &windows).unwrap();
        assert_eq!(text(&last), "https://c.example/");
        assert!(evaluate_get(&property(PROP_URL, &tab_specifier(1, 99)), &windows).is_err());

        let list = evaluate_get(&property(PROP_URL, &tabs_all(&windows_all())), &windows).unwrap();
        assert_eq!(list.list_count(), 3);

        let specifiers =
            evaluate_get(&property(PROP_ACTIVE_TAB, &windows_all()), &windows).unwrap();
        assert_eq!(specifiers.list_count(), 2);

        let window = evaluate_get(&window_specifier(1), &windows).unwrap();
        assert_eq!(window.kind(), TYPE_OBJECT_SPECIFIER);
    }

    #[test]
    fn evaluate_get_exposes_class_and_properties() {
        let windows = fixture();
        let class_window =
            evaluate_get(&property(PROP_CLASS, &window_specifier(1)), &windows).unwrap();
        assert_eq!(type_of(&class_window), CLASS_WINDOW);
        let class_tab =
            evaluate_get(&property(PROP_CLASS, &tab_specifier(1, 1)), &windows).unwrap();
        assert_eq!(type_of(&class_tab), CLASS_TAB);
        let properties =
            evaluate_get(&property(PROP_PROPERTIES, &tab_specifier(1, 1)), &windows).unwrap();
        assert_ne!(properties.kind(), TYPE_NULL);
        assert_eq!(
            properties.key(PROP_CLASS).and_then(|desc| desc.u32()),
            Some(CLASS_TAB)
        );
        assert_eq!(
            properties.key(PROP_URL).map(|desc| text(&desc)),
            Some("https://a.example/".to_string())
        );
        let app = evaluate_get(&property(PROP_CLASS, &Desc::null()), &windows).unwrap();
        assert_eq!(type_of(&app), CLASS_APPLICATION);
    }

    #[test]
    fn evaluate_count_counts_windows_tabs_and_cobjects() {
        let windows = fixture();
        let window_class = Desc::type_code(CLASS_WINDOW);
        let tab_class = Desc::type_code(CLASS_TAB);
        let cobj_class = Desc::type_code(CLASS_COBJECT);
        let count = |direct: Option<&Desc>, each: &Desc| {
            int(&evaluate_count(direct, Some(each), &windows).unwrap())
        };
        assert_eq!(count(None, &window_class), 2);
        assert_eq!(count(Some(&window_specifier(1)), &tab_class), 2);
        assert_eq!(count(Some(&windows_all()), &cobj_class), 2);
        assert_eq!(count(Some(&tabs_all(&windows_all())), &cobj_class), 3);
        assert_eq!(
            count(Some(&tabs_all(&cobj(&windows_all(), 1))), &cobj_class),
            2
        );
        assert_eq!(count(Some(&windows_all()), &tab_class), 3);
        assert!(evaluate_count(Some(&window_specifier(99)), Some(&tab_class), &windows).is_err());
    }

    #[test]
    fn evaluate_exists_says_whether_objects_are_there() {
        let windows = fixture();
        assert!(boolean(&evaluate_exists(&window_specifier(1), &windows)));
        assert!(!boolean(&evaluate_exists(&window_specifier(99), &windows)));
        assert!(boolean(&evaluate_exists(&tab_specifier(1, 1), &windows)));
        assert!(!boolean(&evaluate_exists(&tab_specifier(1, 99), &windows)));
        assert!(boolean(&evaluate_exists(
            &property(PROP_ACTIVE_TAB, &window_specifier(1)),
            &windows
        )));
        assert!(boolean(&evaluate_exists(&Desc::null(), &windows)));
    }

    #[test]
    fn empty_results_keep_their_shape() {
        let url_active = property(PROP_URL, &property(PROP_ACTIVE_TAB, &window_specifier(1)));
        let result = empty_get_result(&url_active);
        assert_eq!(result.kind(), TYPE_UTF8_TEXT);
        assert_eq!(text(&result), "");

        let url_tab_of_every = property(
            PROP_URL,
            &specifier(
                CLASS_TAB,
                Some(&windows_all()),
                FORM_ABSOLUTE_POSITION,
                &Desc::int(1),
            ),
        );
        let result = empty_get_result(&url_tab_of_every);
        assert_ne!(result.kind(), TYPE_UTF8_TEXT);
        assert_ne!(result.kind(), TYPE_NULL);
        assert_eq!(result.list_count(), 0);

        let url_every = property(PROP_URL, &tabs_all(&windows_all()));
        let result = empty_get_result(&url_every);
        assert_ne!(result.kind(), TYPE_NULL);
        assert_eq!(result.list_count(), 0);

        let result = empty_get_result(&windows_all());
        assert_ne!(result.kind(), TYPE_NULL);
        assert_eq!(result.list_count(), 0);

        let active_tab = property(PROP_ACTIVE_TAB, &window_specifier(1));
        assert_eq!(empty_get_result(&active_tab).kind(), TYPE_NULL);
    }
}
