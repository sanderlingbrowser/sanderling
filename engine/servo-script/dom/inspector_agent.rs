/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: lets the inspector run scripts in the page's own world and in others, as Chrome's
//! `Runtime` does. The worlds cannot read each other's objects, so in each of them there is an
//! *agent*, a script that keeps the objects there and speaks of them in texts. Only the scripts in
//! the world with the name [`INSPECTOR_WORLD`] can talk to it.

use std::cell::Cell;
use std::ffi::CStr;
use std::ptr::{self, NonNull};

use embedder_traits::user_contents::UserScriptWorld;
use js::context::JSContext as SafeJSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::{
    CallArgs, HandleValueArray, Heap, JS_GetFunctionObject, JSContext as RawJSContext, JSObject,
};
use js::jsval::{JSVal, ObjectValue, UndefinedValue};
use js::realm::{AutoRealm, CurrentRealm};
use js::rust::wrappers2::{
    Compile1, CurrentGlobalOrNull, JS_CallFunctionName, JS_ClearPendingException,
    JS_ExecuteScript, JS_NewFunction,
};
use js::rust::{HandleObject, MutableHandleValue, transform_str_to_source_text};
use script_bindings::reflector::DomObject;

use crate::dom::bindings::conversions::{StringificationBehavior, root_from_object};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::inspecting::INSPECTOR_WORLD;
use crate::dom::node::Node;
use crate::dom::userscripts::text_argument;
use crate::dom::window::Window;
use crate::scripting::script_execution::{ScriptOptions, fill_compile_options};

/// `__sanderlingAgent(world, text, node, source)`: hands `text` and maybe a node to the agent of the
/// world with this name, or of the page's own if that is empty. `source` is a script that makes the
/// agent, an object, if there is none yet. Returns the agent's text, or a node, or undefined if the
/// agent does not answer.
///
/// - The agent's `start(run, tell)` is called once. `run(source)` runs a script and returns its last
///   value, or throws, and `tell(text)` calls `inspectorReport(world, text)` in the inspector's
///   world.
/// - `ask(text, node)` is called each time.
pub(crate) const AGENT_FUNCTION: &CStr = c"__sanderlingAgent";

thread_local! {
    static RUNS_FOR_INSPECTOR: Cell<bool> = const { Cell::new(false) };
}

/// While a program that inspects the page runs a script in it, the page's security policy does not
/// keep the script from using `eval`, as in Chrome.
pub(crate) fn runs_for_inspector() -> bool {
    RUNS_FOR_INSPECTOR.get()
}

/// What the names of the worlds start with that such a program has asked for. No extension has such
/// a name, as theirs are 32 letters.
const PROGRAM_WORLD: &str = "protocol:";

/// Whether this is one of those worlds.
#[expect(unsafe_code)]
pub(crate) fn is_for_program(realm: &mut CurrentRealm) -> bool {
    let window = GlobalScope::from_current_realm(realm);
    let world = unsafe { CurrentGlobalOrNull(realm) };
    let name = window.as_window().name_of_world(world);
    name.is_some_and(|name| name.starts_with(PROGRAM_WORLD))
}

struct RunningForInspector(bool);

impl RunningForInspector {
    fn start() -> Self {
        Self(RUNS_FOR_INSPECTOR.replace(true))
    }
}

impl Drop for RunningForInspector {
    fn drop(&mut self) {
        RUNS_FOR_INSPECTOR.set(self.0);
    }
}

#[derive(JSTraceable, MallocSizeOf)]
pub(crate) struct Agent {
    world: DOMString,
    // `Heap` values must not move, so this one stays boxed.
    #[ignore_malloc_size_of = "measured by the JS engine"]
    object: Box<Heap<*mut JSObject>>,
}

/// See [`AGENT_FUNCTION`].
#[expect(unsafe_code)]
pub(crate) unsafe extern "C" fn ask_agent(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let world = text_argument(&mut realm, &args, 0);
    let text = text_argument(&mut realm, &args, 1);
    let node = args.get(2).get();
    let node = (node.is_object())
        .then(|| unsafe { root_from_object::<Node>(&mut realm, node.to_object()) }.ok())
        .flatten();
    let global = GlobalScope::from_current_realm(&mut realm);
    let window = global.as_window();
    let _running = RunningForInspector::start();

    let mut answer = None;
    let mut answered_node = None;
    rooted!(&in(&mut realm) let target = window.global_for_agent(&mut realm, &world));
    {
        let mut target_realm = AutoRealm::new_from_handle(&mut realm, target.handle());
        let cx = &mut target_realm.current_realm();
        rooted!(&in(cx) let mut agent = window.agent_of(&world));
        if agent.is_null() {
            let source = {
                // The text is one of the inspector's world, and texts belong to no world.
                rooted!(&in(cx) let source = args.get(3).get());
                match <DOMString as js::conversions::FromJSValConvertible>::from_jsval(
                    cx,
                    source.handle(),
                    StringificationBehavior::Default,
                ) {
                    Ok(js::conversions::ConversionResult::Success(text)) => text.to_string(),
                    _ => String::new(),
                }
            };
            agent.set(start_agent(cx, &source));
            if !agent.is_null() {
                window.agents().borrow_mut().push(Agent {
                    world: world.as_str().into(),
                    object: Heap::boxed(agent.get()),
                });
            }
        }
        if !agent.is_null() {
            rooted!(&in(cx) let mut arguments = Vec::<JSVal>::new());
            rooted!(&in(cx) let mut value = UndefinedValue());
            DOMString::from(text).to_jsval(cx, value.handle_mut());
            arguments.push(value.get());
            if let Some(node) = node {
                node.to_jsval(cx, value.handle_mut());
                arguments.push(value.get());
            }
            if call(cx, agent.handle(), c"ask", &arguments, value.handle_mut()) {
                if value.is_object() {
                    answered_node =
                        unsafe { root_from_object::<Node>(cx, value.to_object()) }.ok();
                } else if value.is_string() {
                    if let Ok(js::conversions::ConversionResult::Success(text)) =
                        <DOMString as js::conversions::FromJSValConvertible>::from_jsval(
                            cx,
                            value.handle(),
                            StringificationBehavior::Default,
                        )
                    {
                        answer = Some(text);
                    }
                }
            }
        }
    }
    rooted!(&in(&mut realm) let mut value = UndefinedValue());
    if let Some(node) = answered_node {
        node.to_jsval(&mut realm, value.handle_mut());
    } else if let Some(answer) = answer {
        answer.to_jsval(&mut realm, value.handle_mut());
    }
    args.rval().set(value.get());
    true
}

/// Null if the script did not make one.
#[expect(unsafe_code)]
fn start_agent(cx: &mut CurrentRealm, source: &str) -> *mut JSObject {
    rooted!(&in(cx) let mut agent = UndefinedValue());
    if !run_text(cx, source, agent.handle_mut()) || !agent.is_object() {
        unsafe { JS_ClearPendingException(cx) };
        return ptr::null_mut();
    }
    rooted!(&in(cx) let object = agent.to_object());
    rooted!(&in(cx) let mut arguments = Vec::<JSVal>::new());
    for function in
        [run as unsafe extern "C" fn(_, _, _) -> _, tell as unsafe extern "C" fn(_, _, _) -> _]
    {
        let function = unsafe { JS_NewFunction(cx, Some(function), 1, 0, ptr::null()) };
        assert!(!function.is_null());
        arguments.push(ObjectValue(unsafe { JS_GetFunctionObject(function) }));
    }
    rooted!(&in(cx) let mut value = UndefinedValue());
    call(cx, object.handle(), c"start", &arguments, value.handle_mut());
    object.get()
}

#[expect(unsafe_code)]
fn call(
    cx: &mut CurrentRealm,
    object: HandleObject,
    name: &CStr,
    arguments: &js::gc::RootedGuard<Vec<JSVal>>,
    result: MutableHandleValue,
) -> bool {
    // The arguments are rooted by the caller, and nobody changes them meanwhile.
    let arguments = HandleValueArray {
        length_: arguments.len(),
        elements_: Vec::as_ptr(arguments),
    };
    let is_done = unsafe { JS_CallFunctionName(cx, object, name.as_ptr(), &arguments, result) };
    if !is_done {
        unsafe { JS_ClearPendingException(cx) };
    }
    is_done
}

/// Leaves an exception to the caller.
#[expect(unsafe_code)]
fn run_text(cx: &mut CurrentRealm, source: &str, value: MutableHandleValue) -> bool {
    let options = fill_compile_options(cx, "", ScriptOptions::ReturnsAValue, None, 1);
    let mut source = transform_str_to_source_text(source);
    rooted!(&in(cx) let script = unsafe { Compile1(cx, options.ptr, &mut source) });
    !script.is_null() && unsafe { JS_ExecuteScript(cx, script.handle(), value) }
}

#[expect(unsafe_code)]
unsafe extern "C" fn run(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let source = text_argument(&mut realm, &args, 0);
    rooted!(&in(&mut realm) let mut value = UndefinedValue());
    if !run_text(&mut realm, &source, value.handle_mut()) {
        return false;
    }
    args.rval().set(value.get());
    true
}

#[expect(unsafe_code)]
unsafe extern "C" fn tell(cx: *mut RawJSContext, argc: libc::c_uint, vp: *mut JSVal) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    args.rval().set(UndefinedValue());
    let mut realm = CurrentRealm::assert(&mut cx);
    let text = text_argument(&mut realm, &args, 0);
    let global = GlobalScope::from_current_realm(&mut realm);
    let window = global.as_window();
    let world = window
        .name_of_world(unsafe { CurrentGlobalOrNull(&realm) })
        .unwrap_or_default();
    window.call_inspector(&mut realm, c"inspectorReport", &[world, text]);
    true
}

impl Window {
    /// Calls a function in the inspector's world, if there is one.
    pub(crate) fn call_inspector(&self, cx: &mut SafeJSContext, name: &CStr, texts: &[String]) {
        rooted!(&in(cx) let inspector = self.existing_world(INSPECTOR_WORLD));
        if inspector.is_null() {
            return;
        }
        let mut realm = AutoRealm::new_from_handle(cx, inspector.handle());
        let cx = &mut realm.current_realm();
        rooted!(&in(cx) let mut arguments = Vec::<JSVal>::new());
        rooted!(&in(cx) let mut value = UndefinedValue());
        for text in texts {
            DOMString::from(text.as_str()).to_jsval(cx, value.handle_mut());
            arguments.push(value.get());
        }
        call(cx, inspector.handle(), name, &arguments, value.handle_mut());
    }

    fn global_for_agent(&self, cx: &mut SafeJSContext, world: &str) -> *mut JSObject {
        if world.is_empty() {
            return self.upcast::<GlobalScope>().reflector().get_jsobject().get();
        }
        let world = UserScriptWorld {
            name: world.into(),
            prelude: Default::default(),
            in_page: false,
        };
        self.world_global(cx, &world)
    }

    fn agent_of(&self, world: &str) -> *mut JSObject {
        let agents = self.agents().borrow();
        let agent = agents.iter().find(|agent| agent.world == *world);
        agent.map_or(ptr::null_mut(), |agent| agent.object.get())
    }
}
