use j8framework::ValueKind;
use j8framework::{Error, ErrorKind, JsObject, NativeClosure, ObjectData, ObjectKind, Property, ProxyData, Scope, Slot, Value};

use crate::{Args, Installer};

struct Reflects;

impl Reflects {
    fn create<'scope>(a: &mut Scope<'scope, '_>, target: Value<'scope>, handler: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let (ValueKind::Object(t), ValueKind::Object(h)) = (target.kind(), handler.kind()) else {
            return Err(a.throw(ErrorKind::Type, "Cannot create proxy with a non-object as target or handler"));
        };
        let data = ProxyData { target: Some(t), handler: Some(h), callable: a.is_callable(target), constructor: a.is_constructor(target) };
        Ok(ObjectData { kind: ObjectKind::Proxy(data), ..ObjectData::default() }.alloc(a.mc))
    }

    fn proxy<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        if new_target == Value::Undefined {
            return Err(a.throw(ErrorKind::Type, "Constructor Proxy requires 'new'"));
        }
        Ok(Self::create(a, args.at(0), args.at(1))?.into())
    }

    fn revocable<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let p = Self::create(a, args.at(0), args.at(1))?;
        let revoke = ObjectData {
            kind: ObjectKind::NativeClosure(NativeClosure { f: Self::revoke, slots: alloc::vec![p.into()], constructor: false, constant: false, quiet: None }),
            proto: Some(a.context.function_proto),
            ..ObjectData::default()
        }
        .alloc(a.mc);
        a.context.name_function(a.mc, revoke, "", Some(0));
        let out = a.object();
        a.create_data_property_or_throw(out, j8framework::Key::Str("proxy"), p.into())?;
        a.create_data_property_or_throw(out, j8framework::Key::Str("revoke"), revoke.into())?;
        Ok(out.into())
    }

    fn revoke<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let target = match &mut f.borrow_mut(a.mc).kind {
            ObjectKind::NativeClosure(c) => core::mem::take(&mut c.slots[0]),
            _ => Value::Undefined,
        };
        if let Some(p) = target.as_object()
            && let ObjectKind::Proxy(d) = &mut p.borrow_mut(a.mc).kind
        {
            d.target = None;
            d.handler = None;
        }
        Ok(Value::Undefined)
    }

    fn target<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>, method: &str) -> Result<JsObject<'scope>, Error> {
        match v.kind() {
            ValueKind::Object(o) => Ok(o),
            _ => Err(a.throw(ErrorKind::Type, &alloc::format!("Reflect.{method} called on non-object"))),
        }
    }

    fn apply<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let f = args.at(0);
        if !a.is_callable(f) {
            let t = a.describe(f);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{t} is not a function")));
        }
        let list = a.list_from_array_like(args.at(2))?;
        a.call(f, args.at(1), &list)
    }

    fn construct<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let f = args.at(0);
        if !a.is_constructor(f) {
            let t = a.describe(f);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{t} is not a constructor")));
        }
        let new_target = if args.len() > 2 { args[2] } else { f };
        if !a.is_constructor(new_target) {
            let t = a.describe(new_target);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{t} is not a constructor")));
        }
        let list = a.list_from_array_like(args.at(1))?;
        a.construct(f, &list, new_target)
    }

    fn define_property<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "defineProperty")?;
        let key = a.to_property_key(args.at(1))?;
        let desc = a.to_property_descriptor(args.at(2))?;
        Ok(a.define_own_property(o, key.key(), desc)?.into())
    }

    fn delete_property<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "deleteProperty")?;
        let key = a.to_property_key(args.at(1))?;
        Ok(a.delete_property(o, key.key())?.into())
    }

    fn get<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "get")?;
        let key = a.to_property_key(args.at(1))?;
        let receiver = if args.len() > 2 { args[2] } else { o.into() };
        a.object_get(o, key.key(), receiver)
    }

    /// What the first argument has for the key that is the second, if that runs no script, see [`Scope::find_slot`].
    fn quickly_find<'scope>(a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Option<Option<Slot<'scope>>> {
        let o = args.at(0).as_object()?;
        let key = args.at(1);
        if key.as_object().is_some() {
            return None;
        }
        let key = a.to_property_key(key).ok()?;
        a.find_slot(o, key.key())
    }

    fn quickly_get<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Option<Value<'scope>> {
        match Self::quickly_find(a, args)? {
            None => Some(Value::Undefined),
            Some(Slot::Data(v)) => Some(v),
            Some(Slot::Accessor { .. }) => None,
        }
    }

    fn get_own_property_descriptor<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "getOwnPropertyDescriptor")?;
        let key = a.to_property_key(args.at(1))?;
        let p = a.get_own_property(o, key.key())?;
        Ok(a.from_property_descriptor(p))
    }

    fn get_prototype_of<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "getPrototypeOf")?;
        Ok(Value::from_proto(a.get_prototype_of(o)?))
    }

    fn has<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "has")?;
        let key = a.to_property_key(args.at(1))?;
        Ok(a.has_key(o, key.key())?.into())
    }

    fn is_extensible<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "isExtensible")?;
        Ok(a.is_extensible(o)?.into())
    }

    fn own_keys<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "ownKeys")?;
        let keys = a.own_property_keys(o)?.into_iter().map(Value::from).collect();
        Ok(a.array(keys).into())
    }

    fn prevent_extensions<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "preventExtensions")?;
        Ok(a.prevent_extensions(o)?.into())
    }

    fn set<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "set")?;
        let key = a.to_property_key(args.at(1))?;
        let receiver = if args.len() > 3 { args[3] } else { o.into() };
        Ok(a.object_set(o, key.key(), args.at(2), receiver)?.into())
    }

    fn set_prototype_of<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::target(a, args.at(0), "setPrototypeOf")?;
        let proto = match args.at(1).kind() {
            ValueKind::Object(p) => Some(p),
            ValueKind::Null => None,
            _ => return Err(a.throw(ErrorKind::Type, "Object prototype may only be an Object or null")),
        };
        Ok(a.set_prototype_of(o, proto)?.into())
    }
}

impl Installer<'_, '_> {
    pub(crate) fn reflect(&mut self) {
        let r = self.context;
        let proxy = r.named_native(self.mc, Reflects::proxy, "Proxy", 2);
        if let ObjectKind::Native(n) = &mut proxy.borrow_mut(self.mc).kind {
            n.constructor = true;
        }
        self.method(proxy, "revocable", Reflects::revocable, 2);
        self.set(r.global, "Proxy", proxy.into());
        let reflect = self.plain();
        let methods: [(&str, j8framework::NativeFn, u32); 13] = [
            ("apply", Reflects::apply, 3),
            ("construct", Reflects::construct, 2),
            ("defineProperty", Reflects::define_property, 3),
            ("deleteProperty", Reflects::delete_property, 2),
            ("get", Reflects::get, 2),
            ("getOwnPropertyDescriptor", Reflects::get_own_property_descriptor, 2),
            ("getPrototypeOf", Reflects::get_prototype_of, 1),
            ("has", Reflects::has, 2),
            ("isExtensible", Reflects::is_extensible, 1),
            ("ownKeys", Reflects::own_keys, 1),
            ("preventExtensions", Reflects::prevent_extensions, 1),
            ("set", Reflects::set, 3),
            ("setPrototypeOf", Reflects::set_prototype_of, 2),
        ];
        for (name, f, n) in methods {
            self.method(reflect, name, f, n);
        }
        self.quick(reflect, "get", Reflects::quickly_get);
        self.asking(reflect, "get", j8framework::Asks::Get);
        self.quick(reflect, "getPrototypeOf", crate::object::Objects::quickly_above);
        self.quick(reflect, "has", |a, _, args| Reflects::quickly_find(a, args).map(|found| found.is_some().into()));
        self.quick(reflect, "isExtensible", crate::object::Objects::quickly_open);
        let apply = reflect.own(self.mc, "apply");
        if let Some(j8framework::ValueKind::Object(f)) = apply.map(Value::kind)
            && let j8framework::ObjectKind::Native(n) = &mut f.borrow_mut(self.mc).kind
        {
            n.forward = j8framework::Forward::Reflect;
        }
        let tag = self.text("Reflect");
        reflect.borrow_mut(self.mc).define_symbol(r.symbols.to_string_tag, Property { slot: j8framework::Slot::Data(tag), enumerable: false, writable: false, configurable: true });
        self.set(r.global, "Reflect", reflect.into());
    }
}
