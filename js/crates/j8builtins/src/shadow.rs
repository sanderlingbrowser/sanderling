//! `ShadowRealm`, for hosts that can make realms (`Platform::new_realm`). Only primitive values and functions go from one realm to the other, and
//! functions only wrapped into one of the realm they go to.
use j8framework::{CodeKind, Error, ErrorKind, JsObject, Key, NativeClosure, ObjectData, ObjectKind, Property, Reaction, Scope, Slot, Value, ValueKind};

use crate::{Args, Installer};

struct Shadow;

/// What a wrapped function has in its slot.
const TARGET: usize = 0;

impl Shadow {
    fn construct<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        if new_target == Value::Undefined {
            return Err(a.throw(ErrorKind::Type, "Constructor ShadowRealm requires 'new'"));
        }
        let proto = a.proto_from_ctor(new_target, a.context.shadow_realm_proto)?;
        let platform = a.platform;
        let Some(realm) = platform.new_realm(a) else { return Err(a.throw(ErrorKind::Type, "no further realm can be made here")) };
        Ok(ObjectData { kind: ObjectKind::ShadowRealm(realm), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into())
    }

    fn realm<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<u16, Error> {
        if let Some(o) = this.as_object()
            && let ObjectKind::ShadowRealm(realm) = o.borrow().kind
        {
            return Ok(realm);
        }
        Err(a.throw(ErrorKind::Type, "a method of ShadowRealm was called on something else"))
    }

    /// `GetWrappedValue`: what `v`, of another realm, is in the running one.
    fn wrap<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        if a.as_any_object(v).is_none() {
            return Ok(v);
        }
        if !a.is_callable(v) {
            return Err(a.throw(ErrorKind::Type, "only primitive values and functions go from one realm to another"));
        }
        let closure = NativeClosure { f: Self::call, slots: alloc::vec![v], constructor: false, constant: false, quiet: None };
        let wrapped = ObjectData { kind: ObjectKind::NativeClosure(closure), proto: Some(a.context.function_proto), ..ObjectData::default() }.alloc(a.mc);
        match Self::name_and_length(a, v) {
            Ok((name, length)) => a.context.name_with(a.mc, wrapped, name, length),
            Err(e) => return Err(Self::of_the_other(a, e)),
        }
        Ok(wrapped.into())
    }

    fn name_and_length<'scope>(a: &mut Scope<'scope, '_>, target: Value<'scope>) -> Result<(Value<'scope>, f64), Error> {
        let length = a.length_of_function(target)?;
        let name = a.get_named(target, "name")?;
        Ok((if name.as_string().is_some() { name } else { a.string("").into() }, length))
    }

    /// An error of the other realm, whose object must not get here.
    fn of_the_other(a: &mut Scope<'_, '_>, e: Error) -> Error {
        match a.raise(e) {
            Error::Exception => {
                let thrown = a.take_exception();
                let text = a.describe(thrown);
                a.throw(ErrorKind::Type, &alloc::format!("the other realm threw {text}"))
            }
            e => e,
        }
    }

    /// The call of a wrapped function.
    fn call<'scope>(a: &mut Scope<'scope, '_>, me: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let target = match &me.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots[TARGET],
            _ => Value::Undefined,
        };
        let Some(function) = a.realm_function(target)? else { return Err(a.throw(ErrorKind::Type, "the wrapped function is gone")) };
        let r = a.at_home_of(function, |a| {
            let mut wrapped = alloc::vec::Vec::with_capacity(args.len());
            for &arg in args {
                wrapped.push(Self::wrap(a, arg)?);
            }
            let this = Self::wrap(a, this)?;
            a.call(target, this, &wrapped)
        });
        match r {
            Ok(v) => Self::wrap(a, v),
            Err(e) => Err(Self::of_the_other(a, e)),
        }
    }

    fn evaluate<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let realm = Self::realm(a, this)?;
        let Some(source) = args.at(0).as_string() else { return Err(a.throw(ErrorKind::Type, "ShadowRealm.prototype.evaluate expects a string")) };
        let text = source.source_text();
        // An error in the syntax is one of this realm.
        match a.in_realm(realm, |a| Ok(a.eval_unraised(&text, CodeKind::Eval, false)))? {
            Ok(v) => Self::wrap(a, v),
            Err(e @ Error::Syntax(..)) => Err(a.raise(e)),
            Err(e) => Err(Self::of_the_other(a, e)),
        }
    }

    fn import_value<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let realm = Self::realm(a, this)?;
        let specifier = a.to_string(args.at(0))?;
        let ValueKind::String(name) = args.at(1).kind() else { return Err(a.throw(ErrorKind::Type, "ShadowRealm.prototype.importValue expects the name of an export")) };
        let result = a.new_promise();
        let (resolve, reject) = a.promise_resolvers(result);
        let closure = |f, slots| NativeClosure { f, slots, constructor: false, constant: false, quiet: None };
        let function = |a: &Scope<'scope, '_>, c| ObjectData { kind: ObjectKind::NativeClosure(c), proto: Some(a.context.function_proto), ..ObjectData::default() }.alloc(a.mc);
        let on_fulfilled = function(a, closure(Self::exported, alloc::vec![name.into()]));
        let on_rejected = function(a, closure(Self::not_imported, alloc::vec::Vec::new()));
        let import = a.in_realm(realm, |a| a.import(specifier.into()));
        let import = match import {
            Ok(import) => import.as_object(),
            Err(e) => return Err(Self::of_the_other(a, e)),
        };
        if let Some(import) = import {
            let capability = j8framework::Capability { promise: result.into(), resolve: resolve.into(), reject: reject.into() };
            a.perform_then(import, Reaction::Then { on_fulfilled: on_fulfilled.into(), on_rejected: on_rejected.into(), capability: Some(capability) });
        }
        Ok(result.into())
    }

    /// The import is done: gives the value asked for.
    fn exported<'scope>(a: &mut Scope<'scope, '_>, me: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let name = match &me.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots[0].as_string(),
            _ => None,
        };
        let (Some(name), Some(module)) = (name, args.at(0).as_object()) else { return Ok(Value::Undefined) };
        let key = Key::Str(&name);
        let known = a.has_own_property(module, key);
        match known {
            Ok(true) => {}
            Ok(false) => return Err(a.throw(ErrorKind::Type, &alloc::format!("the module has no export '{}'", &**name))),
            Err(e) => return Err(Self::of_the_other(a, e)),
        }
        match a.get_key(module.into(), key, module.into()) {
            Ok(v) => Self::wrap(a, v),
            Err(e) => Err(Self::of_the_other(a, e)),
        }
    }

    fn not_imported<'scope>(a: &mut Scope<'scope, '_>, _: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.describe(args.at(0));
        Err(a.throw(ErrorKind::Type, &alloc::format!("the import failed in the other realm: {text}")))
    }
}

/// Gives the running realm the global `ShadowRealm`. For a host whose platform makes realms.
pub fn install_shadow_realm(a: &Scope<'_, '_>) {
    let b = Installer { mc: a.mc, context: a.context.get(), realm: a.context };
    let proto = b.context.shadow_realm_proto;
    b.constructor("ShadowRealm", Shadow::construct, proto, 0);
    b.method(proto, "evaluate", Shadow::evaluate, 1);
    b.method(proto, "importValue", Shadow::import_value, 2);
    let tag = b.text("ShadowRealm");
    proto.borrow_mut(b.mc).define_symbol(b.context.symbols.to_string_tag, Property { slot: Slot::Data(tag), enumerable: false, writable: false, configurable: true });
}
