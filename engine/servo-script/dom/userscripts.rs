/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Scripts that the embedder adds to pages. Sanderling: they can run in an isolated world, only on
//! some URLs, and at the times that extension content scripts expect.

use std::cell::Cell;
use std::ptr::{self, NonNull};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use embedder_traits::user_contents::{
    InheritedAddresses, UserScript, UserScriptRunAt, UserScriptWorld,
};
use embedder_traits::{EmbedderMsg, WorldDocumentId, WorldMessage};
use js::context::JSContext as SafeJSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::{
    CallArgs, GCOptions, GCReason, Heap, JSContext as RawJSContext, JSGCParamKey, JSObject,
};
use js::jsval::JSVal;
use js::realm::{AutoRealm, CurrentRealm};
use js::rust::wrappers2::{
    CurrentGlobalOrNull, JS_DefineFunction, JS_GetGCParameter, NonIncrementalGC, PrepareForFullGC,
};
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::WindowBinding;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::reflector::DomObject;
use script_bindings::root::DomRoot;
use servo_arc::Arc as ServoArc;
use servo_url::ServoUrl;
use style::context::QuirksMode;
use style::media_queries::MediaList;
use style::properties::{LonghandId, PropertyDeclarationId};
use style::stylesheets::{AllowImportRules, Origin, Stylesheet};
use style::values::computed::Image;
use style_traits::ToCss;
use url::Url;

use crate::DomTypeHolder;
use crate::dom::bindings::conversions::{StringificationBehavior, root_from_object};
use crate::dom::bindings::error::{Error, throw_dom_exception};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::embedded_content::htmliframeelement::HTMLIFrameElement;
use crate::dom::html::htmlheadelement::HTMLHeadElement;
use crate::dom::inspecting::{INSPECT_FUNCTION, INSPECTOR_WORLD, inspect};
use crate::dom::inspector_agent::{AGENT_FUNCTION, ask_agent};
use crate::dom::node::{Node, NodeDamage, NodeTraits};
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::window::Window;
use crate::event_loop::recording::{RECORD_FUNCTION, record};
use crate::routed_promise::{RoutedPromiseListener, callback_promise};
use crate::scripting::shared_script::SharedScript;

/// The function a world's scripts use to reach the embedder. The embedder's first script in the
/// world is expected to take it and delete it.
const HOST_FUNCTION: &std::ffi::CStr = c"__sanderlingHost";

/// `run(source, name, inPage)`: runs a script in the world, or among the page's own scripts, and
/// returns its value. Also only for the embedder's first script.
const RUN_FUNCTION: &std::ffi::CStr = c"__sanderlingRun";

/// `style(css, isAdded)`: adds or removes a stylesheet that the page cannot see. It is a user
/// stylesheet, so its `!important` rules win over all of the page's, and it also applies in shadow
/// trees. Also only for the embedder's first script.
const STYLE_FUNCTION: &std::ffi::CStr = c"__sanderlingStyle";

/// `collect()`: frees all the memory that scripts no longer need, if there may be much of it. Takes
/// tens of milliseconds then, so it is for when there is nothing else to do. Also only for the embedder's first script.
const COLLECT_FUNCTION: &std::ffi::CStr = c"__sanderlingCollect";

/// `frame(iframe)`: which frame an `<iframe>` holds, or without one, which frame this page is in.
/// The answer is a text that is the same for both, or undefined. Pages cannot see it, and scripts
/// cannot find it out otherwise for a page from another site. Also only for the embedder's first
/// script.
const FRAME_FUNCTION: &std::ffi::CStr = c"__sanderlingFrame";

/// `busy()`: what the page has started, as a text with four numbers: the milliseconds until its next
/// `setTimeout` is due, or -1, how many files and answers the process has asked for so far, how many
/// of those of this tab are on their way for less than [`LONGEST_AWAITED`], and how often this window
/// has gone to another page. Also only for the embedder's first script.
const BUSY_FUNCTION: &std::ffi::CStr = c"__sanderlingBusy";

/// What takes longer may never end, as with servers that answer when there is news.
const LONGEST_AWAITED: Duration = Duration::from_millis(2500);

/// `shown(element)`: how an element is shown, as a text with a line for each of
/// [`SHOWN_PROPERTIES`], the text's colour, the background's, and whether it has a picture. This takes
/// a small part of the time that asking `getComputedStyle` for each of them does. An empty text is
/// for an element that is not shown. Also only for the embedder's first script.
const SHOWN_FUNCTION: &std::ffi::CStr = c"__sanderlingShown";

const SHOWN_PROPERTIES: [LonghandId; 10] = [
    LonghandId::Display,
    LonghandId::Opacity,
    LonghandId::Visibility,
    LonghandId::Position,
    LonghandId::OverflowX,
    LonghandId::Clip,
    LonghandId::WhiteSpaceCollapse,
    LonghandId::Cursor,
    LonghandId::FontSize,
    LonghandId::BackgroundClip,
];

/// One extension's global for a [`Window`].
#[derive(JSTraceable, MallocSizeOf)]
pub(crate) struct IsolatedWorld {
    name: DOMString,
    // `Heap` values must not move, so this one stays boxed.
    #[ignore_malloc_size_of = "measured by the JS engine"]
    global: Box<Heap<*mut JSObject>>,
    /// From [`STYLE_FUNCTION`], with the text of each.
    #[no_trace]
    #[ignore_malloc_size_of = "small"]
    stylesheets: Vec<(String, ServoArc<Stylesheet>)>,
}

pub(crate) fn load_script(head: &HTMLHeadElement) {
    let doc = head.owner_document();
    let win = DomRoot::from_ref(doc.window());
    // The empty document of a new frame is often only there until the frame's page comes. If it
    // stays, the frame runs the scripts.
    let has_scripts =
        !doc.is_initial_about_blank() && win.has_scripts_to_run(UserScriptRunAt::DocumentStart);
    if !has_scripts && !win.has_ad_blocker_script() {
        return;
    }
    doc.add_delayed_task(task!(UserScriptExecute: |cx, win: DomRoot<Window>, has_scripts: bool| {
        win.run_ad_blocker_script(cx);
        if has_scripts {
            win.run_user_scripts(cx, UserScriptRunAt::DocumentStart);
        }
    }));
}

fn filename_of(script: &UserScript) -> String {
    let path = script.source_file();
    path.map_or_else(String::new, |path| path.to_string_lossy().into_owned())
}

/// Starts to compile the scripts that run on every site, while there is no page yet.
pub(crate) fn compile_common_scripts(cx: &mut SafeJSContext, scripts: &[UserScript]) {
    let some_site = Url::parse("https://example.com/").expect("a valid URL");
    compile_scripts_for(
        cx,
        scripts,
        &some_site,
        &InheritedAddresses::default(),
        true,
    );
}

fn compile_scripts_for(
    cx: &mut SafeJSContext,
    scripts: &[UserScript],
    url: &Url,
    inherited: &InheritedAddresses,
    is_top_level: bool,
) {
    let scripts = scripts
        .iter()
        .filter(|script| script.applies_to(url, inherited, is_top_level))
        .flat_map(|script| {
            let prelude = script
                .world()
                .map(|world| (world.prelude.clone(), String::new()));
            prelude
                .into_iter()
                .chain([(script.shared_script().clone(), filename_of(script))])
        });
    SharedScript::compile_ahead(cx, scripts);
}

impl Window {
    fn has_scripts_to_run(&self, run_at: UserScriptRunAt) -> bool {
        !self.user_script_stages_run().borrow().contains(&run_at) &&
            self.userscripts()
                .iter()
                .any(|script| script.run_at() == run_at)
    }

    /// Runs the scripts for this moment in the life of the page. Does nothing the second time.
    pub(crate) fn run_user_scripts(&self, cx: &mut SafeJSContext, run_at: UserScriptRunAt) {
        if !self.has_scripts_to_run(run_at) {
            return;
        }
        self.user_script_stages_run().borrow_mut().push(run_at);
        let url = self.Document().url();
        let is_top_level = self.is_top_level();
        let inherited = self.inherited_addresses();
        for script in self.userscripts().iter() {
            if script.run_at() == run_at &&
                script.applies_to(url.as_url(), &inherited, is_top_level)
            {
                self.run_user_script(cx, script);
            }
        }
    }

    /// For a document that is complete as soon as it is there.
    pub(crate) fn run_all_user_scripts(&self, cx: &mut SafeJSContext) {
        self.run_user_scripts(cx, UserScriptRunAt::DocumentStart);
        self.run_user_scripts(cx, UserScriptRunAt::DocumentEnd);
        self.run_user_scripts(cx, UserScriptRunAt::DocumentIdle);
    }

    /// Starts to compile the scripts for a page that is about to be parsed.
    pub(crate) fn compile_user_scripts(&self, cx: &mut SafeJSContext, url: &ServoUrl) {
        compile_scripts_for(
            cx,
            &self.userscripts(),
            url.as_url(),
            &self.inherited_addresses(),
            self.is_top_level(),
        );
    }

    pub(crate) fn run_user_script(&self, cx: &mut SafeJSContext, script: &UserScript) {
        let global_scope = self.upcast::<GlobalScope>();
        rooted!(&in(cx) let mut global = global_scope.reflector().get_jsobject().get());
        if let Some(world) = script.world() {
            global.set(self.world_global(cx, world));
        }
        let mut realm = AutoRealm::new_from_handle(cx, global.handle());
        let cx = &mut realm.current_realm();
        _ = global_scope.evaluate_shared_js_on_global(
            cx,
            script.shared_script(),
            &filename_of(script),
        );
    }

    /// The global of the world with this name, which is made if there is none yet.
    #[expect(unsafe_code)]
    pub(crate) fn world_global(&self, cx: &mut SafeJSContext, world_info: &UserScriptWorld) -> *mut JSObject {
        let existing = self.existing_world(&world_info.name);
        if !existing.is_null() {
            return existing;
        }

        rooted!(&in(cx) let mut global = ptr::null_mut::<JSObject>());
        if world_info.in_page {
            global.set(
                self.upcast::<GlobalScope>()
                    .reflector()
                    .get_jsobject()
                    .get(),
            );
        } else {
            let origin = self.Document().origin().clone();
            WindowBinding::Window_Binding::WrapWorldGlobal::<DomTypeHolder>(
                cx,
                &origin,
                self,
                global.handle_mut(),
            );
        }
        let mut realm = AutoRealm::new_from_handle(cx, global.handle());
        for (name, function) in [
            (HOST_FUNCTION, send_to_host as NativeFunction),
            (RUN_FUNCTION, run_script as NativeFunction),
            (STYLE_FUNCTION, change_style as NativeFunction),
            (COLLECT_FUNCTION, collect as NativeFunction),
            (FRAME_FUNCTION, frame as NativeFunction),
            (BUSY_FUNCTION, busy as NativeFunction),
            (SHOWN_FUNCTION, shown as NativeFunction),
        ] {
            let function = unsafe {
                JS_DefineFunction(
                    &mut realm,
                    global.handle(),
                    name.as_ptr(),
                    Some(function),
                    1,
                    0,
                )
            };
            assert!(!function.is_null());
        }
        if world_info.name == INSPECTOR_WORLD {
            let function = unsafe {
                JS_DefineFunction(
                    &mut realm,
                    global.handle(),
                    INSPECT_FUNCTION.as_ptr(),
                    Some(inspect),
                    3,
                    0,
                )
            };
            assert!(!function.is_null());
            let function = unsafe {
                JS_DefineFunction(
                    &mut realm,
                    global.handle(),
                    RECORD_FUNCTION.as_ptr(),
                    Some(record),
                    1,
                    0,
                )
            };
            assert!(!function.is_null());
            let function = unsafe {
                JS_DefineFunction(
                    &mut realm,
                    global.handle(),
                    AGENT_FUNCTION.as_ptr(),
                    Some(ask_agent),
                    4,
                    0,
                )
            };
            assert!(!function.is_null());
        }
        self.isolated_worlds().borrow_mut().push(IsolatedWorld {
            name: world_info.name.as_str().into(),
            global: Heap::boxed(global.get()),
            stylesheets: Vec::new(),
        });
        _ = self.upcast::<GlobalScope>().evaluate_shared_js_on_global(
            &mut realm.current_realm(),
            &world_info.prelude,
            "",
        );
        global.get()
    }

    /// 0 for the page, and another number for each isolated world.
    #[expect(unsafe_code)]
    pub(crate) fn world_number(&self, cx: &SafeJSContext) -> usize {
        if !script_bindings::isolated_world::in_world(cx) {
            return 0;
        }
        let global = unsafe { CurrentGlobalOrNull(cx) };
        let worlds = self.isolated_worlds().borrow();
        let position = worlds.iter().position(|world| world.global.get() == global);
        position.map_or(0, |position| position + 1)
    }

    /// The global of a world, or null if there is none with this name.
    pub(crate) fn existing_world(&self, name: &str) -> *mut JSObject {
        let worlds = self.isolated_worlds().borrow();
        let world = worlds.iter().find(|world| world.name == *name);
        world.map_or(ptr::null_mut(), |world| world.global.get())
    }

    pub(crate) fn name_of_world(&self, global: *mut JSObject) -> Option<String> {
        self.isolated_worlds()
            .borrow()
            .iter()
            .find(|world| world.global.get() == global)
            .map(|world| world.name.to_string())
    }
}

impl Window {
    /// See [`STYLE_FUNCTION`]. A second sheet with the same text changes nothing.
    fn change_world_style(&self, cx: &SafeJSContext, global: *mut JSObject, css: &str, add: bool) {
        let mut worlds = self.isolated_worlds().borrow_mut();
        let Some(world) = worlds.iter_mut().find(|world| world.global.get() == global) else {
            return;
        };
        let position = world.stylesheets.iter().position(|(text, _)| text == css);
        let document = self.Document();
        match (add, position) {
            (true, None) => {
                let lock = &document.shared_style_locks().ua_or_user;
                let stylesheet = ServoArc::new(Stylesheet::from_str(
                    css,
                    document.url().into_url().into(),
                    Origin::User,
                    ServoArc::new(lock.wrap(MediaList::empty())),
                    lock.clone(),
                    None,
                    None,
                    QuirksMode::NoQuirks,
                    AllowImportRules::No,
                ));
                document.add_stylesheet_to_stylist(stylesheet.clone(), None);
                world.stylesheets.push((css.into(), stylesheet));
            },
            (false, Some(position)) => {
                let (_, stylesheet) = world.stylesheets.remove(position);
                self.layout_mut().remove_stylesheet(stylesheet);
            },
            _ => return,
        }
        // So that there is a reflow, which finds out what else the change is about.
        if let Some(root) = document.GetDocumentElement() {
            root.upcast::<Node>().dirty(cx.no_gc(), NodeDamage::Style);
        }
    }
}

/// The argument as a string, or an empty one if it is none.
#[expect(unsafe_code)]
pub(crate) fn text_argument(cx: &mut SafeJSContext, args: &CallArgs, index: u32) -> String {
    rooted!(&in(cx) let argument = args.get(index).get());
    match <DOMString as js::conversions::FromJSValConvertible>::from_jsval(
        cx,
        argument.handle(),
        StringificationBehavior::Default,
    ) {
        Ok(js::conversions::ConversionResult::Success(text)) => text.to_string(),
        _ => String::new(),
    }
}

/// See [`STYLE_FUNCTION`].
#[expect(unsafe_code)]
unsafe extern "C" fn change_style(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let window = GlobalScope::from_current_realm(&mut realm);
    let css = text_argument(&mut realm, &args, 0);
    let add = args.get(1).get() == js::jsval::BooleanValue(true);
    let global = unsafe { CurrentGlobalOrNull(&realm) };
    window
        .as_window()
        .change_world_style(&realm, global, &css, add);
    args.rval().set(js::jsval::UndefinedValue());
    true
}

/// In bytes. This is without what the objects refer to, such as long texts, which is far more.
const ENOUGH_TO_COLLECT: u32 = 1 << 20;

thread_local! {
    static USED_AFTER_COLLECTING: Cell<u32> = const { Cell::new(0) };
}

/// See [`COLLECT_FUNCTION`].
#[expect(unsafe_code)]
unsafe extern "C" fn collect(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let used = |cx: &SafeJSContext| unsafe { JS_GetGCParameter(cx, JSGCParamKey::JSGC_BYTES) };
    unsafe {
        CallArgs::from_vp(vp, argc)
            .rval()
            .set(js::jsval::UndefinedValue());
    }
    if used(&cx) <
        USED_AFTER_COLLECTING
            .get()
            .saturating_add(ENOUGH_TO_COLLECT)
    {
        return true;
    }
    unsafe {
        PrepareForFullGC(&cx);
        NonIncrementalGC(&mut cx, GCOptions::Shrink, GCReason::API);
    }
    USED_AFTER_COLLECTING.set(used(&cx));
    servo_allocator::release_memory();
    true
}

/// See [`FRAME_FUNCTION`].
#[expect(unsafe_code)]
unsafe extern "C" fn frame(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let argument = args.get(0).get();
    let id = if argument.is_object() {
        unsafe { root_from_object::<HTMLIFrameElement>(&mut realm, argument.to_object()) }
            .ok()
            .and_then(|iframe| iframe.browsing_context_id())
    } else {
        let window = GlobalScope::from_current_realm(&mut realm);
        Some(window.as_window().window_proxy().browsing_context_id())
    };
    rooted!(&in(&mut realm) let mut value = js::jsval::UndefinedValue());
    if let Some(id) = id {
        DOMString::from(format!("{id:?}")).to_jsval(&mut realm, value.handle_mut());
    }
    args.rval().set(value.get());
    true
}

thread_local! {
    /// When an agent that drives the browser last wanted something from a page of this thread.
    static LAST_NEED_OF_AGENT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn note_agent() {
    if embedder_traits::IS_AUTOMATED.load(Ordering::Relaxed) {
        LAST_NEED_OF_AGENT.set(Some(Instant::now()));
    }
}

/// Whether an agent waits for a page of this thread, so that drawing it is urgent.
pub(crate) fn is_agent_waiting() -> bool {
    const LIMIT: Duration = Duration::from_millis(200);
    LAST_NEED_OF_AGENT
        .get()
        .is_some_and(|last| last.elapsed() < LIMIT)
}

/// See [`BUSY_FUNCTION`].
#[expect(unsafe_code)]
unsafe extern "C" fn busy(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let global = GlobalScope::from_current_realm(&mut realm);
    let window = global.as_window();
    note_agent();
    let next = window.with_timers(|timers| timers.next_timeout());
    let next = next.map_or(-1, |next| next.as_millis() as i64);
    let (asked, running) =
        net_traits::count_awaited_fetches(window.webview_id(), LONGEST_AWAITED);
    let answer = format!("{next} {asked} {running} {}", window.departures());
    rooted!(&in(&mut realm) let mut value = js::jsval::UndefinedValue());
    DOMString::from(answer).to_jsval(&mut realm, value.handle_mut());
    args.rval().set(value.get());
    true
}

/// See [`SHOWN_FUNCTION`].
#[expect(unsafe_code)]
unsafe extern "C" fn shown(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let argument = args.get(0).get();
    let element = argument
        .is_object()
        .then(|| unsafe { root_from_object::<Element>(&mut realm, argument.to_object()) }.ok())
        .flatten();
    let mut answer = String::new();
    if let Some(style) = element.and_then(|element| element.style(&mut realm)) {
        for property in SHOWN_PROPERTIES {
            answer += &style.computed_value_to_string(PropertyDeclarationId::Longhand(property));
            answer.push('\n');
        }
        let background = style.get_background();
        for color in [
            style.get_inherited_text().color,
            style.resolve_color(&background.background_color),
        ] {
            answer += &color.to_css_string();
            answer.push('\n');
        }
        let mut pictures = background.background_image.0.iter();
        if pictures.any(|picture| !matches!(picture, Image::None)) {
            answer.push_str("picture");
        }
    }
    rooted!(&in(&mut realm) let mut value = js::jsval::UndefinedValue());
    DOMString::from(answer).to_jsval(&mut realm, value.handle_mut());
    args.rval().set(value.get());
    true
}

type NativeFunction = unsafe extern "C" fn(*mut RawJSContext, libc::c_uint, *mut JSVal) -> bool;

/// See [`RUN_FUNCTION`]. Returns undefined if the script fails, which the console then shows.
#[expect(unsafe_code)]
unsafe extern "C" fn run_script(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let cx = &mut cx;
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(cx);
    let global_scope = GlobalScope::from_current_realm(&mut realm);
    let source = text_argument(&mut realm, &args, 0);
    let name = text_argument(&mut realm, &args, 1);
    let in_page = args.get(2).get() == js::jsval::BooleanValue(true);

    rooted!(&in(&mut realm) let mut value = js::jsval::UndefinedValue());
    if in_page {
        rooted!(&in(&mut realm) let page = global_scope.reflector().get_jsobject().get());
        let mut page_realm = AutoRealm::new_from_handle(&mut realm, page.handle());
        _ = global_scope.evaluate_js_on_global(
            &mut page_realm.current_realm(),
            source.into(),
            &name,
            None,
            Some(value.handle_mut()),
        );
    } else {
        _ = global_scope.evaluate_js_on_global(
            &mut realm,
            source.into(),
            &name,
            None,
            Some(value.handle_mut()),
        );
    }
    // Only plain values can leave the page's realm.
    if in_page && value.is_object() {
        value.set(js::jsval::UndefinedValue());
    }
    if !unsafe { js::rust::wrappers2::JS_WrapValue(&mut realm, value.handle_mut()) } {
        return false;
    }
    args.rval().set(value.get());
    true
}

/// `__sanderlingHost(message)`: sends a string to the embedder and returns a promise for its answer.
#[expect(unsafe_code)]
unsafe extern "C" fn send_to_host(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let cx = &mut cx;
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(cx);
    let global = GlobalScope::from_current_realm(&mut realm);
    let window = global.as_window();

    let world = window.name_of_world(unsafe { CurrentGlobalOrNull(&realm) });
    rooted!(&in(&mut realm) let argument = args.get(0).get());
    let message = <DOMString as js::conversions::FromJSValConvertible>::from_jsval(
        &mut realm,
        argument.handle(),
        StringificationBehavior::Default,
    );
    let (Some(world), Ok(js::conversions::ConversionResult::Success(message))) = (world, message)
    else {
        throw_dom_exception(
            &mut realm,
            &global,
            Error::Type(c"expected a string, from an extension".into()),
        );
        return false;
    };

    let promise = Promise::new_in_realm(&mut realm);
    let callback = callback_promise(
        &promise,
        window,
        global.task_manager().dom_manipulation_task_source(),
    );
    window.has_sent_to_host().set(true);
    let url = window.Document().url();
    window.send_to_embedder(EmbedderMsg::WorldMessage(
        window.webview_id(),
        WorldMessage {
            world,
            document: WorldDocumentId(window.pipeline_id()),
            site: window.inherited_addresses().site(url.as_url()).clone(),
            url: url.into_url(),
            is_top_level: window.is_top_level(),
            body: message.to_string(),
        },
        callback,
    ));
    rooted!(&in(&mut realm) let mut value = js::jsval::UndefinedValue());
    promise.to_jsval(&mut realm, value.handle_mut());
    args.rval().set(value.get());
    true
}

impl RoutedPromiseListener<DomTypeHolder, Result<String, String>> for Window {
    fn handle_response(
        &self,
        cx: &mut SafeJSContext,
        response: Result<String, String>,
        promise: &RootedPromise,
    ) {
        note_agent();
        match response {
            Ok(answer) => promise.resolve_native(cx, &DOMString::from(answer)),
            Err(message) => promise.reject_native(cx, &DOMString::from(message)),
        }
    }
}
