//! Rust values inside objects.

use crate::{Descriptor, Error, ErrorKind, JsObject, Key, Property, PropertyKey, Scope, ScopeLocal, Value};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;

pub unsafe trait HostObject<'scope>: Send + Sync + 'scope {
    fn trace(&self, t: &mut crate::Tracer<'_>);

    fn relocate(&mut self, t: &mut crate::Tracer<'_>);

    fn find(&self, brand: core::any::TypeId) -> Option<core::ptr::NonNull<()>>;

    fn find_mut(&mut self, brand: core::any::TypeId) -> Option<core::ptr::NonNull<()>>;
}

pub struct Host<'scope>(Box<dyn HostObject<'scope> + 'scope>);

unsafe impl crate::Trace for Host<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.0.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.0.relocate(t);
    }
}

impl fmt::Debug for Host<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Host")
    }
}

impl<'scope> Host<'scope> {
    pub fn new(v: impl HostObject<'scope>) -> Self {
        Self(Box::new(v))
    }

    /// The address of the data, for an embedder that knows its type.
    #[inline]
    pub fn address(&self) -> *const () {
        (&raw const *self.0).cast()
    }

    pub fn find(&self, brand: core::any::TypeId) -> Option<core::ptr::NonNull<()>> {
        self.0.find(brand)
    }

    pub fn find_mut(&mut self, brand: core::any::TypeId) -> Option<core::ptr::NonNull<()>> {
        self.0.find_mut(brand)
    }
}

pub type HostData<'scope> = ScopeLocal<'scope, crate::GcCell<'scope, Host<'scope>>>;

/// What can be done with an object besides using its properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Calls {
    No,
    Call,
    /// Also with `new`.
    Construct,
}

/// The behaviour of an object whose properties the embedder answers for: each method is one of the object's internal methods.
pub trait Exotic: Sync {
    fn get_prototype_of<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Option<JsObject<'scope>>, Error>;

    fn set_prototype_of<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, proto: Option<JsObject<'scope>>) -> Result<bool, Error>;

    fn is_extensible<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<bool, Error>;

    fn prevent_extensions<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<bool, Error>;

    fn get_own_property<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<Option<Property<'scope>>, Error>;

    fn define_own_property<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>, desc: Descriptor<'scope>) -> Result<bool, Error>;

    fn has<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error>;

    fn get<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error>;

    fn set<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error>;

    fn delete<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error>;

    fn own_keys<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Vec<PropertyKey<'scope>>, Error>;

    /// The prototype of `o`, if reading a property that this has, or inherits, comes down to reading it there with `o` as `this`. If there is a second
    /// object, that must not have the property: it holds what scripts added to `o`. Not for names that are numbers. Runs no script.
    fn front<'scope>(&self, _: JsObject<'scope>) -> Option<(JsObject<'scope>, Option<JsObject<'scope>>)> {
        None
    }

    /// As [`Self::get`] for the number `i`, if that is quicker.
    fn get_index<'scope>(&self, _: &mut Scope<'scope, '_>, _: JsObject<'scope>, _i: u32) -> Option<Result<Value<'scope>, Error>> {
        None
    }

    /// As [`Self::has`] for the number `i`, if that is quicker.
    fn has_index<'scope>(&self, _: &mut Scope<'scope, '_>, _: JsObject<'scope>, _i: u32) -> Option<Result<bool, Error>> {
        None
    }

    /// Never changes, nor differs between objects with this behaviour.
    fn calls(&self) -> Calls {
        Calls::No
    }

    /// Only asked for if `calls` allows it.
    fn call<'scope>(&self, a: &mut Scope<'scope, '_>, _: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Err(a.throw(ErrorKind::Type, "object is not a function"))
    }

    /// Only asked for if `calls` allows it.
    fn construct<'scope>(&self, a: &mut Scope<'scope, '_>, _: JsObject<'scope>, _: &[Value<'scope>], _: Value<'scope>) -> Result<Value<'scope>, Error> {
        Err(a.throw(ErrorKind::Type, "object is not a constructor"))
    }

    /// Whether the object counts as an array, as a proxy of one does.
    fn is_array(&self, _: JsObject<'_>) -> bool {
        false
    }
}

/// Defines the properties of the objects that are [`crate::ObjectKind::Unmade`] together, and makes them ordinary ones.
pub type Make = for<'scope> fn(&crate::Mutation<'scope>, crate::ScopeLocal<'scope, crate::Context<'scope>>);

/// Properties of an object that the embedder makes when they are first asked for.
pub trait Resolver: Sync {
    /// The object has no property `key`: define it, if the embedder has one.
    fn resolve<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<(), Error>;

    /// All keys are asked for: define what is missing.
    fn resolve_all<'scope>(&self, a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<(), Error>;
}

impl fmt::Debug for dyn Exotic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Exotic")
    }
}

impl fmt::Debug for dyn Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolver")
    }
}
