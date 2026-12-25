//! Explicit resource management: what a disposable stack holds, and how it is disposed of.

use alloc::vec::Vec;

use crate::{Collect, Error, ErrorKind, JsObject, JsSymbol, ObjectKind, Property, Scope, Value, ValueKind};

/// How a resource is disposed of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum Disposal {
    /// `method` is called on the resource.
    Method,
    /// The same, for the synchronous method of an asynchronous resource. What it returns is not waited for.
    SyncMethod,
    /// `method` is called with the resource.
    Adopted,
    /// `method` is called with nothing.
    Deferred,
    /// `await using` of `null` or `undefined`: there is only the wait.
    Nothing,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Resource<'scope> {
    pub value: Value<'scope>,
    pub method: Value<'scope>,
    pub how: Disposal,
    /// Whether what `method` returns is waited for.
    pub waits: bool,
}

/// The resources of a `DisposableStack`, an `AsyncDisposableStack` or a block with `using`.
#[derive(Debug, Default, Collect)]
#[collect(no_drop)]
pub struct Disposables<'scope> {
    pub resources: Vec<Resource<'scope>>,
    pub asynchronous: bool,
    pub disposed: bool,
    /// What was thrown so far.
    pub thrown: Option<Value<'scope>>,
    needs_wait: bool,
    has_waited: bool,
}

impl Disposables<'_> {
    #[must_use]
    pub fn new(asynchronous: bool) -> Self {
        Self { asynchronous, ..Self::default() }
    }
}

impl<'scope> Scope<'scope, '_> {
    /// Runs `f` on the resources that `stack` holds, if it is a disposable stack.
    pub fn with_disposables<T>(&self, stack: JsObject<'scope>, f: impl FnOnce(&mut Disposables<'scope>) -> T) -> Option<T> {
        match &mut stack.borrow_mut(self.mc).kind {
            ObjectKind::DisposableStack(d) => Some(f(d)),
            _ => None,
        }
    }

    pub fn add_resource(&self, stack: JsObject<'scope>, resource: Resource<'scope>) {
        self.with_disposables(stack, |d| d.resources.push(resource));
    }

    fn dispose_method(&mut self, v: Value<'scope>, symbol: JsSymbol<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let method = self.get_symbol(v, symbol, v)?;
        if method.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable(method) {
            return Err(self.throw(ErrorKind::Type, "The dispose method of a resource is not a function"));
        }
        Ok(Some(method))
    }

    /// The resource that `using` or `await using` makes of `v`, if any.
    pub fn resource_of(&mut self, v: Value<'scope>, waits: bool) -> Result<Option<Resource<'scope>>, Error> {
        if v.is_nullish() {
            return Ok(waits.then_some(Resource { value: Value::Undefined, method: Value::Undefined, how: Disposal::Nothing, waits }));
        }
        if v.as_object().is_none() {
            let what = self.describe(v);
            return Err(self.throw(ErrorKind::Type, &alloc::format!("{what} is not an object and cannot be disposed of")));
        }
        if waits && let Some(method) = self.dispose_method(v, self.context.symbols.async_dispose)? {
            return Ok(Some(Resource { value: v, method, how: Disposal::Method, waits }));
        }
        match self.dispose_method(v, self.context.symbols.dispose)? {
            Some(method) => Ok(Some(Resource { value: v, method, how: if waits { Disposal::SyncMethod } else { Disposal::Method }, waits })),
            None => Err(self.throw(ErrorKind::Type, "The resource has no dispose method")),
        }
    }

    /// Notes that disposing of `stack` threw `v`. An earlier error becomes the one it suppresses.
    pub fn suppress(&self, stack: JsObject<'scope>, v: Value<'scope>) {
        let earlier = self.with_disposables(stack, |d| d.thrown).flatten();
        let thrown = match earlier {
            None => v,
            Some(suppressed) => {
                let e = self.error(ErrorKind::Suppressed, "");
                e.remove(self.mc, "message");
                e.define(self.mc, "error", Property::hidden(v));
                e.define(self.mc, "suppressed", Property::hidden(suppressed));
                e.into()
            }
        };
        self.with_disposables(stack, |d| d.thrown = Some(thrown));
    }

    /// Disposes of the resources of `stack`, the last first, up to one that has to be waited for: then the promise to
    /// wait for, and the caller goes on with this once it is settled. A rejection goes to [`Scope::suppress`]. `None`
    /// when all is done.
    pub fn dispose_resources(&mut self, stack: JsObject<'scope>) -> Result<Option<Value<'scope>>, Error> {
        loop {
            let next = self.with_disposables(stack, |d| {
                let sync_after_nothing = d.resources.last().is_none_or(|r| !r.waits);
                if d.needs_wait && !d.has_waited && sync_after_nothing {
                    d.needs_wait = false;
                    return Err(());
                }
                Ok(d.resources.pop())
            });
            let resource = match next {
                Some(Err(())) => return Ok(Some(self.promise_resolve(Value::Undefined)?.into())),
                Some(Ok(Some(r))) => r,
                Some(Ok(None)) | None => return Ok(None),
            };
            let called = match resource.how {
                Disposal::Method | Disposal::SyncMethod => self.call(resource.method, resource.value, &[]),
                Disposal::Adopted => self.call(resource.method, Value::Undefined, &[resource.value]),
                Disposal::Deferred => self.call(resource.method, Value::Undefined, &[]),
                Disposal::Nothing => {
                    self.with_disposables(stack, |d| d.needs_wait = true);
                    continue;
                }
            };
            let waited = match called {
                Ok(_) if !resource.waits => continue,
                Ok(v) => {
                    let v = if resource.how == Disposal::SyncMethod { Value::Undefined } else { v };
                    self.promise_resolve(v).map(Value::from)
                }
                Err(Error::Exception) if resource.how == Disposal::SyncMethod => {
                    let reason = self.take_exception();
                    let p = self.new_promise();
                    self.reject_promise(p, reason);
                    Ok(p.into())
                }
                Err(e) => Err(e),
            };
            match waited {
                Ok(p) => {
                    self.with_disposables(stack, |d| d.has_waited = true);
                    return Ok(Some(p));
                }
                Err(Error::Exception) => {
                    let thrown = self.take_exception();
                    self.suppress(stack, thrown);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The end of disposing: throws what was thrown on the way.
    pub fn disposed(&self, stack: JsObject<'scope>) -> Result<(), Error> {
        match self.with_disposables(stack, |d| d.thrown.take()).flatten() {
            Some(v) => Err(self.throw_value(v)),
            None => Ok(()),
        }
    }

    /// The `return` method of an iterator, for its `[Symbol.dispose]`.
    pub fn iterator_return(&mut self, iterator: Value<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let method = self.get_named(iterator, "return")?;
        if method.is_nullish() {
            return Ok(None);
        }
        if !matches!(method.kind(), ValueKind::Object(_)) || !self.is_callable(method) {
            return Err(self.throw(ErrorKind::Type, "The iterator's 'return' is not a function"));
        }
        Ok(Some(method))
    }
}
