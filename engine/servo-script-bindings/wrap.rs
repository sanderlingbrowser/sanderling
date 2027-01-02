/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::ffi::c_void;
use std::ptr;

use js::JSCLASS_IS_GLOBAL;
use js::context::JSContext;
use js::gc::{HandleObject, MutableHandleObject};
use js::glue::SetProxyReservedSlot;
use js::jsapi::{JS_SetReservedSlot, JSAutoRealm, JSClass, JSObject};
use js::jsval::{PrivateValue, UndefinedValue};
use js::rust::wrappers2::{
    JS_InitializePropertiesFromCompatibleNativeObject, JS_WrapObject, NewProxyObject,
};
use js::rust::{
    Handle, get_context_realm, get_object_class, get_object_realm, new_object_for_page,
};

use crate::conversions::DOM_OBJECT_SLOT;
use crate::import::module::JS_GetReservedSlot;
use crate::js::JS_NewObjectWithGivenProto;
use crate::proxyhandler::ensure_expando_object;
use crate::root::{DomRoot, MaybeUnreflectedDom, Root};
use crate::utils::{DOM_PROTO_UNFORGEABLE_HOLDER_SLOT, get_proto_or_iface_array};
use crate::{DomObject, DomTypes, MutDomObject};

type ProtoObjectFn = fn(&mut js::context::JSContext, HandleObject, MutableHandleObject);

/// TODO: unforgeable is missing
pub(crate) struct WrapConfig {
    pub(crate) is_maybe_cross_origin_object: bool,
    pub(crate) is_proxy: bool,
    pub(crate) proxy_handler: Option<*const c_void>,
    pub(crate) class: Option<&'static JSClass>,
    // this function has to be more general because we do not have the correct type for globalscope.
    pub(crate) proto_object_fn: ProtoObjectFn,
    /// Where the prototype is among those of the global object, once `proto_object_fn` has made it.
    pub(crate) proto_index: usize,
    pub(crate) has_legacy_unforgeable_members: bool,
}

#[cfg_attr(crown, allow(crown::unrooted_must_root))]
pub(crate) unsafe fn wrap<T: MutDomObject, D: DomTypes>(
    cx: &mut JSContext,
    scope: &D::GlobalScope,
    given_proto: Option<js::rust::Handle<*mut JSObject>>,
    raw: Root<MaybeUnreflectedDom<T>>,
    config: WrapConfig,
) -> DomRoot<T> {
    unsafe {
        rooted!(&in(cx) let mut obj = ptr::null_mut::<JSObject>());
        wrap_object(
            cx,
            &scope.reflector().get_jsobject(),
            given_proto,
            raw.as_ptr() as *const c_void,
            &config,
            obj.handle_mut(),
        );
        raw.reflect_with(obj.get())
    }
}

// `wrap` is instantiated many times, so we move most of the code into this non-generic helper.
unsafe fn wrap_object(
    cx: &mut JSContext,
    scope: &HandleObject,
    given_proto: Option<js::rust::Handle<*mut JSObject>>,
    raw: *const c_void,
    config: &WrapConfig,
    mut rval: MutableHandleObject,
) {
    unsafe {
        assert!(!scope.get().is_null());
        assert!(((*get_object_class(scope.get())).flags & JSCLASS_IS_GLOBAL) != 0);

        // Added for Sanderling: nearly all elements, texts and events of a page come this way.
        if let Some(class) = config.class {
            let proto = (*get_proto_or_iface_array(scope.get()))[config.proto_index];
            // `new Event()` gives the prototype that it would have anyway.
            let is_usual = given_proto.is_none_or(|given| given.is_null() || *given == proto);
            if is_usual && !proto.is_null() {
                let made = new_object_for_page(cx, class, scope.get(), proto, raw);
                if !made.is_null() {
                    rval.set(made);
                    if config.has_legacy_unforgeable_members {
                        copy_unforgeable_members(cx, proto, rval.handle());
                    }
                    return;
                }
            }
        }

        let _ac = JSAutoRealm::new(cx.raw_cx(), scope.get());

        rooted!(&in(cx) let mut canonical_proto = ptr::null_mut::<JSObject>());
        (config.proto_object_fn)(cx, *scope, canonical_proto.handle_mut());
        assert!(!canonical_proto.is_null());

        rooted!(&in(cx) let mut proto = ptr::null_mut::<JSObject>());
        // Sanderling: it is null when an isolated world makes the object. See `get_desired_proto`.
        if let Some(given) = given_proto.filter(|given| !given.is_null()) {
            proto.set(*given);
            if get_context_realm(cx.raw_cx()) != get_object_realm(*given) {
                assert!(JS_WrapObject(cx, proto.handle_mut()));
            }
        } else {
            proto.set(*canonical_proto);
        }

        if config.is_proxy {
            let handler: *const libc::c_void = config.proxy_handler.unwrap();

            if config.is_maybe_cross_origin_object {
                rval.set(NewProxyObject(
                    cx,
                    handler,
                    Handle::undefined(),
                    ptr::null_mut(),
                    ptr::null(),
                    true,
                ));
            } else {
                rval.set(NewProxyObject(
                    cx,
                    handler,
                    Handle::undefined(),
                    proto.get(),
                    ptr::null(),
                    false,
                ));
            };

            assert!(!rval.is_null());
            SetProxyReservedSlot(rval.get(), 0, &PrivateValue(raw));
        } else {
            rval.set(JS_NewObjectWithGivenProto(
                cx,
                Some(config.class.unwrap()),
                proto.handle(),
            ));
            assert!(!rval.is_null());
            JS_SetReservedSlot(rval.get(), DOM_OBJECT_SLOT, &PrivateValue(raw));
        };

        // From here on we copy the legacy unforgeable properties to instance which was originally in a different function.
        if config.has_legacy_unforgeable_members {
            rooted!(&in(cx) let mut expando = ptr::null_mut::<JSObject>());
            if config.is_proxy {
                ensure_expando_object(cx, rval.handle(), expando.handle_mut());
            }

            let to = if config.is_proxy {
                expando.handle()
            } else {
                rval.handle()
            };
            copy_unforgeable_members(cx, canonical_proto.get(), to);
        }
    }
}

/// Gives an object of the page the properties that scripts can't take from it, which an object in a slot of its
/// prototype has.
unsafe fn copy_unforgeable_members(cx: &mut JSContext, proto: *mut JSObject, to: HandleObject) {
    unsafe {
        let mut slot = UndefinedValue();
        JS_GetReservedSlot(proto, DOM_PROTO_UNFORGEABLE_HOLDER_SLOT, &mut slot);
        rooted!(&in(cx) let unforgeable_holder = slot.to_object());
        assert!(JS_InitializePropertiesFromCompatibleNativeObject(
            cx,
            to,
            unforgeable_holder.handle()
        ));
    }
}
