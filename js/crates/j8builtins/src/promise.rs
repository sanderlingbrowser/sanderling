use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{Capability, Error, ErrorKind, JsObject, Key, NativeClosure, ObjectData, ObjectKind, Property, Reaction, Scope, Slot, Value};

use crate::buffer::Buffers;
use crate::{Args, Installer};

struct Promises;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combinator {
    All,
    AllSettled,
    Any,
    Race,
}

mod slot {
    pub const CALLED: usize = 0;
    /// The names, for a result with names.
    pub const KEYS: usize = 5;
    pub const INDEX: usize = 1;
    pub const VALUES: usize = 2;
    pub const SETTLE: usize = 3;
    pub const REMAINING: usize = 4;
}

impl Promises {
    fn is_intrinsic<'scope>(a: &Scope<'scope, '_>, c: Value<'scope>) -> bool {
        matches!(c.kind(), ValueKind::Object(o) if j8framework::ScopeLocal::ptr_eq(o, a.context.promise_ctor))
    }

    fn closure<'scope>(a: &Scope<'scope, '_>, f: j8framework::ClosureFn, slots: Vec<Value<'scope>>, length: u32) -> JsObject<'scope> {
        let o = ObjectData { kind: ObjectKind::NativeClosure(NativeClosure { f, slots, constructor: false, constant: false, quiet: None }), proto: Some(a.context.function_proto), ..ObjectData::default() }.alloc(a.mc);
        a.context.name_function(a.mc, o, "", Some(length));
        o
    }

    fn slots(f: JsObject<'_>) -> Vec<Value<'_>> {
        match &f.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots.clone(),
            _ => Vec::new(),
        }
    }

    fn set_slot<'scope>(a: &Scope<'scope, '_>, f: JsObject<'scope>, i: usize, v: Value<'scope>) {
        if let ObjectKind::NativeClosure(c) = &mut f.borrow_mut(a.mc).kind {
            c.slots[i] = v;
        }
    }

    fn capability_executor<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = Self::slots(f);
        if s[0] != Value::Undefined || s[1] != Value::Undefined {
            return Err(a.throw(ErrorKind::Type, "Promise executor has already been invoked with non-undefined arguments"));
        }
        Self::set_slot(a, f, 0, args.at(0));
        Self::set_slot(a, f, 1, args.at(1));
        Ok(Value::Undefined)
    }

    fn new_capability<'scope>(a: &mut Scope<'scope, '_>, c: Value<'scope>) -> Result<Capability<'scope>, Error> {
        if Self::is_intrinsic(a, c) {
            let p = a.new_promise();
            let (resolve, reject) = a.promise_resolvers(p);
            return Ok(Capability { promise: p.into(), resolve: resolve.into(), reject: reject.into() });
        }
        if !a.is_constructor(c) {
            return Err(a.throw(ErrorKind::Type, "Promise capability constructor is not a constructor"));
        }
        let executor = Self::closure(a, Self::capability_executor, alloc::vec![Value::Undefined, Value::Undefined], 2);
        let promise = a.construct(c, &[executor.into()], c)?;
        let s = Self::slots(executor);
        if !a.is_callable(s[0]) || !a.is_callable(s[1]) {
            return Err(a.throw(ErrorKind::Type, "Promise resolve or reject function is not callable"));
        }
        Ok(Capability { promise, resolve: s[0], reject: s[1] })
    }

    /// [`Self::new_capability`] for a promise that is settled with [`Scope::settle_capability`], and once at most.
    fn private_capability<'scope>(a: &mut Scope<'scope, '_>, c: Value<'scope>) -> Result<Capability<'scope>, Error> {
        if Self::is_intrinsic(a, c) { Ok(Capability::plain(a.new_promise())) } else { Self::new_capability(a, c) }
    }

    fn resolve_with<'scope>(a: &mut Scope<'scope, '_>, c: Value<'scope>, x: Value<'scope>) -> Result<Value<'scope>, Error> {
        if Scope::is_promise(x) {
            let xc = a.get_named(x, "constructor")?;
            if xc.same_value(c) {
                return Ok(x);
            }
        }
        let cap = Self::private_capability(a, c)?;
        a.settle_capability(&cap, Ok(x))?;
        Ok(cap.promise)
    }

    fn construct<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        let executor = args.at(0);
        if new_target == Value::Undefined {
            return Err(a.throw(ErrorKind::Type, "Promise constructor cannot be invoked without 'new'"));
        }
        if !a.is_callable(executor) {
            let what = a.describe(executor);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("Promise resolver {what} is not a function")));
        }
        let proto = a.proto_from_ctor(new_target, a.context.promise_proto)?;
        let p = a.new_promise();
        p.set_proto(a.mc, Some(proto));
        let (resolve, reject) = a.promise_resolvers(p);
        match a.call(executor, Value::Undefined, &[resolve.into(), reject.into()]) {
            Ok(_) => {}
            Err(Error::Exception) => {
                let reason = a.take_exception();
                a.call(reject.into(), Value::Undefined, &[reason])?;
            }
            Err(e) => return Err(e),
        }
        Ok(p.into())
    }

    fn this_object<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<Value<'scope>, Error> {
        match this.kind() {
            ValueKind::Object(_) => Ok(this),
            _ => Err(a.throw(ErrorKind::Type, "Promise method called on a non-object")),
        }
    }

    fn resolve<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let c = Self::this_object(a, this)?;
        Self::resolve_with(a, c, args.at(0))
    }

    fn reject<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let cap = Self::private_capability(a, this)?;
        a.settle_capability(&cap, Err(args.at(0)))?;
        Ok(cap.promise)
    }

    fn with_resolvers<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let cap = Self::new_capability(a, this)?;
        let o = a.object();
        a.create_data_property_or_throw(o, Key::Str("promise"), cap.promise)?;
        a.create_data_property_or_throw(o, Key::Str("resolve"), cap.resolve)?;
        a.create_data_property_or_throw(o, Key::Str("reject"), cap.reject)?;
        Ok(o.into())
    }

    fn try_<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let c = Self::this_object(a, this)?;
        match a.call(args.at(0), Value::Undefined, args.get(1..).unwrap_or(&[])) {
            Ok(v) => Self::resolve_with(a, c, v),
            Err(Error::Exception) => {
                let reason = a.take_exception();
                let cap = Self::private_capability(a, c)?;
                a.settle_capability(&cap, Err(reason))?;
                Ok(cap.promise)
            }
            Err(e) => Err(e),
        }
    }

    fn this_promise<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        match this.kind() {
            ValueKind::Object(o) if Scope::is_promise(this) => Ok(o),
            _ => Err(a.throw(ErrorKind::Type, "Promise.prototype method called on a non-promise")),
        }
    }

    fn then<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let p = Self::this_promise(a, this)?;
        let c = Buffers::species_constructor(a, this, a.context.promise_ctor.into())?;
        let cap = Self::private_capability(a, c)?;
        a.perform_then(p, Reaction::Then { on_fulfilled: args.at(0), on_rejected: args.at(1), capability: Some(cap) });
        Ok(cap.promise)
    }

    fn catch<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let then = a.get_named(this, "then")?;
        a.call(then, this, &[Value::Undefined, args.at(0)])
    }

    fn finally<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let p = Self::this_object(a, this)?;
        let c = Buffers::species_constructor(a, p, a.context.promise_ctor.into())?;
        let f = args.at(0);
        let (then_f, catch_f): (Value<'scope>, Value<'scope>) =
            if a.is_callable(f) { (Self::closure(a, Self::then_finally, alloc::vec![f, c], 1).into(), Self::closure(a, Self::catch_finally, alloc::vec![f, c], 1).into()) } else { (f, f) };
        let then = a.get_named(p, "then")?;
        a.call(then, p, &[then_f, catch_f])
    }

    fn finally_step<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, v: Value<'scope>, rethrow: bool) -> Result<Value<'scope>, Error> {
        let s = Self::slots(f);
        let result = a.call(s[0], Value::Undefined, &[])?;
        let p = Self::resolve_with(a, s[1], result)?;
        let thunk = Self::closure(a, if rethrow { Self::thrower } else { Self::value_thunk }, alloc::vec![v], 0);
        let then = a.get_named(p, "then")?;
        a.call(then, p, &[thunk.into()])
    }

    fn then_finally<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::finally_step(a, f, args.at(0), false)
    }

    fn catch_finally<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::finally_step(a, f, args.at(0), true)
    }

    fn value_thunk<'scope>(_: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(Self::slots(f)[0])
    }

    fn thrower<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Err(a.throw_value(Self::slots(f)[0]))
    }

    fn all<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::combine(a, this, args.at(0), Combinator::All)
    }

    fn all_settled<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::combine(a, this, args.at(0), Combinator::AllSettled)
    }

    fn any<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::combine(a, this, args.at(0), Combinator::Any)
    }

    fn race<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::combine(a, this, args.at(0), Combinator::Race)
    }

    fn reject_on<'scope>(a: &mut Scope<'scope, '_>, cap: &Capability<'scope>, e: Error) -> Result<Value<'scope>, Error> {
        match e {
            Error::Exception => {
                let reason = a.take_exception();
                a.call(cap.reject, Value::Undefined, &[reason])?;
                Ok(cap.promise)
            }
            e => Err(e),
        }
    }

    fn combine<'scope>(a: &mut Scope<'scope, '_>, c: Value<'scope>, iterable: Value<'scope>, how: Combinator) -> Result<Value<'scope>, Error> {
        let cap = Self::new_capability(a, c)?;
        let resolve = match a.get_named(c, "resolve") {
            Ok(f) if a.is_callable(f) => f,
            Ok(_) => {
                let e = a.throw(ErrorKind::Type, "Promise resolve is not a function");
                return Self::reject_on(a, &cap, e);
            }
            Err(e) => return Self::reject_on(a, &cap, e),
        };
        let it = match a.get_iterator(iterable) {
            Ok(it) => it,
            Err(e) => return Self::reject_on(a, &cap, e),
        };
        let mut done = false;
        match Self::perform(a, c, resolve, it, &cap, how, &mut done) {
            Ok(v) => Ok(v),
            Err(e) => {
                let e = if done { e } else { a.iterator_close_abrupt(it.iterator, e) };
                Self::reject_on(a, &cap, e)
            }
        }
    }

    fn all_keyed<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::combine_keyed(a, this, args.at(0), Combinator::All)
    }

    fn all_settled_keyed<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::combine_keyed(a, this, args.at(0), Combinator::AllSettled)
    }

    fn combine_keyed<'scope>(a: &mut Scope<'scope, '_>, c: Value<'scope>, promises: Value<'scope>, how: Combinator) -> Result<Value<'scope>, Error> {
        let cap = Self::new_capability(a, c)?;
        match Self::perform_keyed(a, c, promises, &cap, how) {
            Ok(()) => Ok(cap.promise),
            Err(e) => Self::reject_on(a, &cap, e),
        }
    }

    fn perform_keyed<'scope>(a: &mut Scope<'scope, '_>, c: Value<'scope>, promises: Value<'scope>, cap: &Capability<'scope>, how: Combinator) -> Result<(), Error> {
        let resolve = a.get_named(c, "resolve")?;
        if !a.is_callable(resolve) {
            return Err(a.throw(ErrorKind::Type, "Promise resolve is not a function"));
        }
        let Some(source) = promises.as_object() else {
            let t = a.describe(promises);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{t} is not an object")));
        };
        let (keys, values) = (a.array(Vec::new()), a.array(Vec::new()));
        let remaining = Self::box_value(a, 1.0.into());
        let mut index = 0.0;
        for key in a.own_property_keys(source)? {
            if !a.get_own_property(source, key.key())?.is_some_and(|p| p.enumerable) {
                continue;
            }
            let v = a.get_key(promises, key.key(), promises)?;
            keys.elements().push(a.mc, Value::from(key));
            values.elements().push(a.mc, Value::Undefined);
            let next = a.call(resolve, c, &[v])?;
            let called = Self::box_value(a, false.into());
            let element = |f: j8framework::ClosureFn| -> Value<'scope> { Self::closure(a, f, alloc::vec![called, index.into(), values.into(), cap.resolve, remaining, keys.into()], 1).into() };
            let (on_fulfilled, on_rejected) = if how == Combinator::All { (element(Self::all_element), cap.reject) } else { (element(Self::settled_fulfilled), element(Self::settled_rejected)) };
            Self::remaining_add(a, remaining, 1.0)?;
            let then = a.get_named(next, "then")?;
            a.call(then, next, &[on_fulfilled, on_rejected])?;
            index += 1.0;
        }
        if Self::remaining_add(a, remaining, -1.0)? == 0.0 {
            let result = Self::keyed_result(a, keys, values)?;
            a.call(cap.resolve, Value::Undefined, &[result])?;
        }
        Ok(())
    }

    fn keyed_result<'scope>(a: &mut Scope<'scope, '_>, keys: JsObject<'scope>, values: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        let o = j8framework::ObjectData { proto: None, ..j8framework::ObjectData::default() }.alloc(a.mc);
        for i in 0..keys.elements().len() {
            let key = a.to_property_key(keys.elements().get(i).unwrap_or_default())?;
            a.create_data_property_or_throw(o, key.key(), values.elements().get(i).unwrap_or_default())?;
        }
        Ok(o.into())
    }

    fn box_value<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>) -> Value<'scope> {
        a.array(alloc::vec![v]).into()
    }

    fn remaining_add<'scope>(a: &mut Scope<'scope, '_>, remaining: Value<'scope>, d: f64) -> Result<f64, Error> {
        let n = a.get_index(remaining, 0.0)?;
        let Some(n) = n.as_number() else { return Ok(0.0) };
        a.set_index(remaining, 0.0, (n + d).into())?;
        Ok(n + d)
    }

    fn perform<'scope>(
        a: &mut Scope<'scope, '_>,
        c: Value<'scope>,
        resolve: Value<'scope>,
        it: j8framework::IterRecord<'scope>,
        cap: &Capability<'scope>,
        how: Combinator,
        done: &mut bool,
    ) -> Result<Value<'scope>, Error> {
        let values = a.array(Vec::new());
        let remaining = Self::box_value(a, 1.0.into());
        let mut index = 0.0;
        loop {
            let next = match a.iterator_step(it) {
                Ok(n) => n,
                Err(e) => {
                    *done = true;
                    return Err(e);
                }
            };
            let Some(v) = next else {
                *done = true;
                if how != Combinator::Race && Self::remaining_add(a, remaining, -1.0)? == 0.0 {
                    Self::finish(a, how, values, cap)?;
                }
                return Ok(cap.promise);
            };
            if how != Combinator::Race {
                a.create_index(values, index, Value::Undefined)?;
            }
            let next_promise = a.call(resolve, c, &[v])?;
            let element = |a: &mut Scope<'scope, '_>, f: j8framework::ClosureFn, settle: Value<'scope>, called: Value<'scope>| -> Value<'scope> {
                Self::closure(a, f, alloc::vec![called, index.into(), values.into(), settle, remaining], 1).into()
            };
            let (on_fulfilled, on_rejected) = match how {
                Combinator::Race => (cap.resolve, cap.reject),
                Combinator::All => {
                    let called = Self::box_value(a, false.into());
                    (element(a, Self::all_element, cap.resolve, called), cap.reject)
                }
                Combinator::AllSettled => {
                    let called = Self::box_value(a, false.into());
                    (element(a, Self::settled_fulfilled, cap.resolve, called), element(a, Self::settled_rejected, cap.resolve, called))
                }
                Combinator::Any => {
                    let called = Self::box_value(a, false.into());
                    (cap.resolve, element(a, Self::any_element, cap.reject, called))
                }
            };
            if how != Combinator::Race {
                Self::remaining_add(a, remaining, 1.0)?;
            }
            let then = a.get_named(next_promise, "then")?;
            a.call(then, next_promise, &[on_fulfilled, on_rejected])?;
            index += 1.0;
        }
    }

    fn finish<'scope>(a: &mut Scope<'scope, '_>, how: Combinator, values: JsObject<'scope>, cap: &Capability<'scope>) -> Result<(), Error> {
        let list = a.list_from_array_like(values.into())?;
        let arr = a.array(list);
        if how == Combinator::Any {
            let e = a.error(ErrorKind::Aggregate, "All promises were rejected");
            e.define(a.mc, "errors", Property::hidden(arr.into()));
            a.call(cap.reject, Value::Undefined, &[e.into()])?;
        } else {
            a.call(cap.resolve, Value::Undefined, &[arr.into()])?;
        }
        Ok(())
    }

    fn element_step<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, v: Value<'scope>, how: Combinator) -> Result<Value<'scope>, Error> {
        let s = Self::slots(f);
        if a.get_index(s[slot::CALLED], 0.0)? == Value::Bool(true) {
            return Ok(Value::Undefined);
        }
        a.set_index(s[slot::CALLED], 0.0, true.into())?;
        let (ValueKind::Number(index), ValueKind::Object(values)) = (s[slot::INDEX].kind(), s[slot::VALUES].kind()) else { return Ok(Value::Undefined) };
        a.create_index(values, index, v)?;
        if Self::remaining_add(a, s[slot::REMAINING], -1.0)? == 0.0 {
            let Some(values) = s[slot::VALUES].as_object() else { return Ok(Value::Undefined) };
            if let Some(keys) = s.get(slot::KEYS).and_then(|k| k.as_object()) {
                let result = Self::keyed_result(a, keys, values)?;
                return a.call(s[slot::SETTLE], Value::Undefined, &[result]);
            }
            let list = a.list_from_array_like(values.into())?;
            let arr = a.array(list);
            if how == Combinator::Any {
                let e = a.error(ErrorKind::Aggregate, "All promises were rejected");
                e.define(a.mc, "errors", Property::hidden(arr.into()));
                return a.call(s[slot::SETTLE], Value::Undefined, &[e.into()]);
            }
            return a.call(s[slot::SETTLE], Value::Undefined, &[arr.into()]);
        }
        Ok(Value::Undefined)
    }

    fn all_element<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::element_step(a, f, args.at(0), Combinator::All)
    }

    fn any_element<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::element_step(a, f, args.at(0), Combinator::Any)
    }

    fn settled<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, v: Value<'scope>, fulfilled: bool) -> Result<Value<'scope>, Error> {
        let s = Self::slots(f);
        if a.get_index(s[slot::CALLED], 0.0)? == Value::Bool(true) {
            return Ok(Value::Undefined);
        }
        let o = a.object();
        let status = a.string(if fulfilled { "fulfilled" } else { "rejected" });
        a.create_data_property_or_throw(o, Key::Str("status"), status.into())?;
        a.create_data_property_or_throw(o, Key::Str(if fulfilled { "value" } else { "reason" }), v)?;
        Self::element_step(a, f, o.into(), Combinator::AllSettled)
    }

    fn settled_fulfilled<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::settled(a, f, args.at(0), true)
    }

    fn settled_rejected<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::settled(a, f, args.at(0), false)
    }

    fn species<'scope>(_: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(this)
    }
}

impl Installer<'_, '_> {
    pub(crate) fn promise(&mut self) {
        let r = self.context;
        let proto = r.promise_proto;
        let ctor = r.promise_ctor;
        ctor.borrow_mut(self.mc).kind = ObjectKind::Native(j8framework::Native::constructor(Promises::construct));
        r.name_function(self.mc, ctor, "Promise", Some(1));
        ctor.define(self.mc, "prototype", Property { slot: Slot::Data(proto.into()), enumerable: false, writable: false, configurable: false });
        self.set(proto, "constructor", ctor.into());
        self.set(r.global, "Promise", ctor.into());
        let statics: [(&str, j8framework::NativeFn, u32); 10] = [
            ("all", Promises::all, 1),
            ("allSettled", Promises::all_settled, 1),
            ("allKeyed", Promises::all_keyed, 1),
            ("allSettledKeyed", Promises::all_settled_keyed, 1),
            ("any", Promises::any, 1),
            ("race", Promises::race, 1),
            ("reject", Promises::reject, 1),
            ("resolve", Promises::resolve, 1),
            ("try", Promises::try_, 1),
            ("withResolvers", Promises::with_resolvers, 0),
        ];
        for (name, f, n) in statics {
            self.method(ctor, name, f, n);
        }
        let species = r.named_native(self.mc, Promises::species, "get [Symbol.species]", 0);
        ctor.borrow_mut(self.mc).define_symbol(r.symbols.species, Property { slot: Slot::Accessor { get: Some(species), set: None }, enumerable: false, writable: false, configurable: true });
        self.method(proto, "then", Promises::then, 2);
        self.method(proto, "catch", Promises::catch, 1);
        self.method(proto, "finally", Promises::finally, 1);
    }
}
