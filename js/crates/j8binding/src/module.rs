use alloc::string::String;
use alloc::vec::Vec;

use j8framework::{Error, JsObject, Property, Scope, Value};

use crate::{Glue, Member, Object};

pub trait Install {
    fn install_into<'scope>(a: &mut Scope<'scope, '_>, target: JsObject<'scope>);
}

pub trait Module: Object {
    const SPECIFIERS: &'static [&'static str];
}

impl Glue {
    pub fn spawn<'scope>(a: &mut Scope<'scope, '_>, future: impl core::future::Future<Output = j8framework::Settle> + Send + 'static) -> Result<j8framework::Value<'scope>, j8framework::Error> {
        let promise = a.new_promise();
        let (resolve, reject) = a.promise_resolvers(promise);
        let job = j8framework::AsyncJob::new(a.global(resolve.into()), a.global(reject.into()), alloc::boxed::Box::pin(future));
        match a.spawn(job) {
            Ok(()) => Ok(promise.into()),
            Err(_) => Err(a.throw(j8framework::ErrorKind::Type, "async host functions need a runtime with an event loop (j8::Runtime::run_until_idle)")),
        }
    }

    pub fn settle<T: for<'g> crate::IntoJs<'g> + Send + 'static>(out: T) -> j8framework::Settle {
        alloc::boxed::Box::new(move |a: &mut Scope<'_, '_>| out.into_js(a))
    }

    /// The realm's hidden registry: where `natives: [..]` and `modules: [..]` are installed. It is the realm's host
    /// object (`Scope::host_object`), so no global, prototype or binding leads to it; the host hands it to the code
    /// it trusts (a prelude, an entry module's default export) as an argument.
    pub fn natives<'scope>(a: &mut Scope<'scope, '_>) -> JsObject<'scope> {
        a.host_object()
    }

    /// A plain object with no prototype, for the registry and the tables in it: a lookup that misses ends there
    /// instead of reaching `Object.prototype`, where script can plant getters.
    pub fn bare<'scope>(a: &mut Scope<'scope, '_>) -> JsObject<'scope> {
        j8framework::ObjectData { proto: None, ..j8framework::ObjectData::default() }.alloc(a.mc)
    }

    /// Freeze `target` and every plain object reachable from it through data properties, giving each a null
    /// prototype on the way. Functions keep their prototype (they are called, not searched). Call it last, after
    /// everything is installed.
    pub fn seal<'scope>(a: &mut Scope<'scope, '_>, target: JsObject<'scope>) -> Result<(), Error> {
        let mut seen: Vec<JsObject<'scope>> = Vec::new();
        let mut work = alloc::vec![target];
        while let Some(o) = work.pop() {
            if seen.iter().any(|s| j8framework::ScopeLocal::ptr_eq(*s, o)) {
                continue;
            }
            seen.push(o);
            if !Self::is_function(o) {
                o.set_proto(a.mc, None);
            }
            for key in a.own_property_keys(o)? {
                if let Some(Property { slot: j8framework::Slot::Data(v), .. }) = a.get_own_property(o, key.key())?
                    && let Some(inner) = v.as_object()
                    && Self::is_plain(inner)
                {
                    work.push(inner);
                }
            }
            a.set_integrity_level(o, j8framework::Integrity::Frozen)?;
        }
        Ok(())
    }

    fn is_function(o: JsObject<'_>) -> bool {
        matches!(o.borrow().kind, j8framework::ObjectKind::Function(_) | j8framework::ObjectKind::Native(_) | j8framework::ObjectKind::NativeClosure(_) | j8framework::ObjectKind::Bound(_))
    }

    fn is_plain(o: JsObject<'_>) -> bool {
        matches!(o.borrow().kind, j8framework::ObjectKind::Ordinary)
    }

    #[doc(hidden)]
    pub fn register_module<M: Module>(a: &mut Scope<'_, '_>) {
        let registry = Self::natives(a);
        let m = <M as Object>::install(a, registry);
        let frozen = a.set_integrity_level(m, j8framework::Integrity::Frozen);
        debug_assert!(matches!(frozen, Ok(true)), "a module object just made can be frozen");
        for spec in M::SPECIFIERS {
            registry.define(a.mc, spec, Property::hidden(m.into()));
        }
    }

    /// The export names `import … from spec` sees for module `M`: `default` (the module object) and each member.
    #[doc(hidden)]
    pub fn module_exports<M: Module>(spec: &str) -> Option<Vec<String>> {
        if !M::SPECIFIERS.contains(&spec) {
            return None;
        }
        let mut out = alloc::vec![String::from("default")];
        for member in M::MEMBERS {
            let name = match member {
                Member::Method { name, .. } | Member::Static { name, .. } | Member::Accessor { name, .. } => name,
            };
            out.push(String::from(*name));
        }
        Some(out)
    }

    /// The value of export `name` of module `M`, read from the registry in Rust.
    #[doc(hidden)]
    pub fn module_export<'scope, M: Module>(a: &mut Scope<'scope, '_>, spec: &str, name: &str) -> Option<Result<Value<'scope>, Error>> {
        if !M::SPECIFIERS.contains(&spec) {
            return None;
        }
        let canonical = M::SPECIFIERS.first()?;
        let registry = Self::natives(a);
        Some(a.get_named(registry.into(), canonical).and_then(|m| if name == "default" { Ok(m) } else { a.get_named(m, name) }))
    }
}
