//! `DisposableStack`, `AsyncDisposableStack`, and the dispose methods of iterators.

use alloc::boxed::Box;
use alloc::vec::Vec;

use j8framework::{ClosureFn, Disposables, Disposal, Error, ErrorKind, JsObject, NativeClosure, NativeFn, ObjectData, ObjectKind, Property, Reaction, Resource, Scope, Value};

use crate::{Args, Installer};

struct Stacks;

/// What is told of disposing asynchronously: the stack and the promise that `disposeAsync` returned.
const STACK: usize = 0;
const PROMISE: usize = 1;

impl Stacks {
    const fn name(asynchronous: bool) -> &'static str {
        if asynchronous { "AsyncDisposableStack" } else { "DisposableStack" }
    }

    fn construct<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        if new_target == Value::Undefined {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("Constructor {} requires 'new'", Self::name(ASYNC))));
        }
        let proto = if ASYNC { a.context.async_disposable_stack_proto } else { a.context.disposable_stack_proto };
        Ok(a.create_from_ctor(new_target, proto, ObjectKind::DisposableStack(Box::new(Disposables::new(ASYNC))))?.into())
    }

    fn this<'scope, const ASYNC: bool>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        match this.as_object() {
            Some(o) if a.with_disposables(o, |d| d.asynchronous) == Some(ASYNC) => Ok(o),
            _ => Err(a.throw(ErrorKind::Type, &alloc::format!("{} method called on an incompatible receiver", Self::name(ASYNC)))),
        }
    }

    fn is_disposed<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>) -> bool {
        a.with_disposables(o, |d| d.disposed).unwrap_or(true)
    }

    fn pending<'scope, const ASYNC: bool>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let o = Self::this::<ASYNC>(a, this)?;
        if Self::is_disposed(a, o) {
            return Err(a.throw(ErrorKind::Reference, "The stack has already been disposed of"));
        }
        Ok(o)
    }

    fn get_disposed<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::this::<ASYNC>(a, this)?;
        Ok(Self::is_disposed(a, o).into())
    }

    fn use_<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::pending::<ASYNC>(a, this)?;
        if let Some(resource) = a.resource_of(args.at(0), ASYNC)? {
            a.add_resource(o, resource);
        }
        Ok(args.at(0))
    }

    fn add<'scope, const ASYNC: bool>(a: &Scope<'scope, '_>, this: Value<'scope>, value: Value<'scope>, method: Value<'scope>, how: Disposal) -> Result<(), Error> {
        let o = Self::pending::<ASYNC>(a, this)?;
        if !a.is_callable(method) {
            return Err(a.throw(ErrorKind::Type, "The function that disposes of a resource must be callable"));
        }
        a.add_resource(o, Resource { value, method, how, waits: ASYNC });
        Ok(())
    }

    fn adopt<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::add::<ASYNC>(a, this, args.at(0), args.at(1), Disposal::Adopted)?;
        Ok(args.at(0))
    }

    fn defer<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::add::<ASYNC>(a, this, Value::Undefined, args.at(0), Disposal::Deferred)?;
        Ok(Value::Undefined)
    }

    fn move_<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::pending::<ASYNC>(a, this)?;
        let mut moved = Disposables::new(ASYNC);
        a.with_disposables(o, |d| {
            moved.resources = core::mem::take(&mut d.resources);
            d.disposed = true;
        });
        let proto = if ASYNC { a.context.async_disposable_stack_proto } else { a.context.disposable_stack_proto };
        Ok(ObjectData { kind: ObjectKind::DisposableStack(Box::new(moved)), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into())
    }

    fn dispose<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::this::<false>(a, this)?;
        if a.with_disposables(o, |d| core::mem::replace(&mut d.disposed, true)) == Some(false) {
            a.dispose_resources(o)?;
            a.disposed(o)?;
        }
        Ok(Value::Undefined)
    }

    // ---- asynchronously ----

    fn closure<'scope>(a: &Scope<'scope, '_>, f: ClosureFn, slots: Vec<Value<'scope>>) -> Value<'scope> {
        let o = ObjectData { kind: ObjectKind::NativeClosure(NativeClosure { f, slots, constructor: false, constant: false, quiet: None }), proto: Some(a.context.function_proto), ..ObjectData::default() }.alloc(a.mc);
        a.context.name_function(a.mc, o, "", Some(1));
        o.into()
    }

    fn slot<'scope>(f: JsObject<'scope>, i: usize) -> Option<JsObject<'scope>> {
        match &f.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots.get(i)?.as_object(),
            _ => None,
        }
    }

    fn rejected<'scope>(a: &mut Scope<'scope, '_>, p: JsObject<'scope>, e: Error) -> Result<Value<'scope>, Error> {
        match e {
            Error::Exception => {
                let reason = a.take_exception();
                a.reject_promise(p, reason);
                Ok(p.into())
            }
            e => Err(e),
        }
    }

    fn dispose_async<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let p = a.new_promise();
        let o = match Self::this::<true>(a, this) {
            Ok(o) => o,
            Err(e) => return Self::rejected(a, p, e),
        };
        if a.with_disposables(o, |d| core::mem::replace(&mut d.disposed, true)) == Some(false) {
            Self::advance(a, o, p)?;
        } else {
            a.resolve_promise(p, Value::Undefined)?;
        }
        Ok(p.into())
    }

    /// Disposes until something has to be waited for, or to the end, which settles `p`.
    fn advance<'scope>(a: &mut Scope<'scope, '_>, stack: JsObject<'scope>, p: JsObject<'scope>) -> Result<(), Error> {
        if let Some(waited) = a.dispose_resources(stack)?.and_then(Value::as_object) {
            let slots = alloc::vec![stack.into(), p.into()];
            let (on_fulfilled, on_rejected) = (Self::closure(a, Self::fulfilled, slots.clone()), Self::closure(a, Self::failed, slots));
            a.perform_then(waited, Reaction::Then { on_fulfilled, on_rejected, capability: None });
            return Ok(());
        }
        match a.disposed(stack) {
            Ok(()) => a.resolve_promise(p, Value::Undefined),
            Err(e) => Self::rejected(a, p, e).map(drop),
        }
    }

    fn fulfilled<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let (Some(stack), Some(p)) = (Self::slot(f, STACK), Self::slot(f, PROMISE)) {
            Self::advance(a, stack, p)?;
        }
        Ok(Value::Undefined)
    }

    fn failed<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(stack) = Self::slot(f, STACK) {
            a.suppress(stack, args.at(0));
        }
        Self::fulfilled(a, f, this, args)
    }

    // ---- iterators ----

    fn iterator<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(method) = a.iterator_return(this)? {
            a.call(method, this, &[])?;
        }
        Ok(Value::Undefined)
    }

    fn async_iterator<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let p = a.new_promise();
        let returned = match a.iterator_return(this) {
            Ok(None) => {
                a.resolve_promise(p, Value::Undefined)?;
                return Ok(p.into());
            }
            Ok(Some(method)) => a.call(method, this, &[]),
            Err(e) => Err(e),
        };
        match returned.and_then(|v| a.promise_resolve(v)) {
            Ok(waited) => {
                let (resolve, reject) = a.promise_resolvers(p);
                let capability = j8framework::Capability { promise: p.into(), resolve: resolve.into(), reject: reject.into() };
                let on_fulfilled = Self::closure(a, Self::nothing, Vec::new());
                a.perform_then(waited, Reaction::Then { on_fulfilled, on_rejected: Value::Undefined, capability: Some(capability) });
                Ok(p.into())
            }
            Err(e) => Self::rejected(a, p, e),
        }
    }

    fn nothing<'scope>(_: &mut Scope<'scope, '_>, _: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(Value::Undefined)
    }
}

impl Installer<'_, '_> {
    pub(crate) fn disposables(&mut self) {
        self.disposable_stack::<false>("dispose", Stacks::dispose);
        self.disposable_stack::<true>("disposeAsync", Stacks::dispose_async);
        let r = self.context;
        r.symbol_method(self.mc, r.iterator_proto, r.symbols.dispose, Stacks::iterator, 0);
        r.symbol_method(self.mc, r.async_iterator_proto, r.symbols.async_dispose, Stacks::async_iterator, 0);
    }

    fn disposable_stack<const ASYNC: bool>(&mut self, dispose: &str, f: NativeFn) {
        let r = self.context;
        let (proto, symbol) = if ASYNC { (r.async_disposable_stack_proto, r.symbols.async_dispose) } else { (r.disposable_stack_proto, r.symbols.dispose) };
        self.constructor(Stacks::name(ASYNC), Stacks::construct::<ASYNC>, proto, 0);
        self.method(proto, "adopt", Stacks::adopt::<ASYNC>, 2);
        self.method(proto, "defer", Stacks::defer::<ASYNC>, 1);
        self.method(proto, dispose, f, 0);
        self.getter(proto, "disposed", Stacks::get_disposed::<ASYNC>);
        self.method(proto, "move", Stacks::move_::<ASYNC>, 0);
        self.method(proto, "use", Stacks::use_::<ASYNC>, 1);
        if let Some(f) = proto.own(self.mc, dispose) {
            proto.borrow_mut(self.mc).define_symbol(symbol, Property::hidden(f));
        }
    }
}
