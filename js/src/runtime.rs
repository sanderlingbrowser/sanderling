use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::time::Duration;

use j8executor::{EventLoop, EventLoopSet, Executor, WebAssembly};
use j8framework::{Error, ErrorKind, HeapLimitCallback, HeapRoomCallback, ModuleLoad, ModuleLookup, Platform, Pool, Scope, ScopeGlobal, ScriptKind, Source, Task, Value, ValueBrand};

pub trait Host {
    fn install(a: &mut Scope<'_, '_>);

    /// The export names of the native module `specifier`, if this runtime has one.
    fn module_exports(specifier: &str) -> Option<Vec<String>>;

    /// The value of export `name` of the native module `specifier`.
    fn module_export<'scope>(a: &mut Scope<'scope, '_>, specifier: &str, name: &str) -> Option<Result<Value<'scope>, Error>>;

    fn preludes(out: &mut Vec<(&'static str, &'static str)>);
}

pub struct HostPlatform<H, P> {
    inner: P,
    _host: PhantomData<fn() -> H>,
}

impl<H: Host, P: Platform> HostPlatform<H, P> {
    pub fn new(inner: P) -> Self {
        Self { inner, _host: PhantomData }
    }

    pub fn inner(&self) -> &P {
        &self.inner
    }
}

impl<H, P: Pool> Pool for HostPlatform<H, P> {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, jobs: Vec<Task<'_>>) {
        self.inner.run(jobs);
    }
}

impl<H: Host, P: Platform> Platform for HostPlatform<H, P> {
    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn wall_clock(&self) -> Duration {
        self.inner.wall_clock()
    }

    fn load_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), Error> {
        if H::module_exports(specifier).is_some() {
            return Err(scope.throw(ErrorKind::Type, &format!("{specifier} is a native module: load it with load_module_with_cache")));
        }
        self.inner.load_module(scope, referrer, specifier)
    }

    fn load_module_with_cache(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str, cached: &ModuleLookup<'_>) -> Result<ModuleLoad, Error> {
        match H::module_exports(specifier) {
            Some(exports) => Ok(ModuleLoad::Host { path: specifier.to_owned(), exports }),
            None => self.inner.load_module_with_cache(scope, referrer, specifier, cached),
        }
    }

    fn host_module<'scope>(&self, scope: &mut Scope<'scope, '_>, path: &str, name: &str) -> Result<Value<'scope>, Error> {
        match H::module_export(scope, path, name) {
            Some(value) => value,
            None => self.inner.host_module(scope, path, name),
        }
    }

    fn locale(&self) -> Option<String> {
        self.inner.locale()
    }

    fn time_zone(&self) -> Option<String> {
        self.inner.time_zone()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn unhandled_rejection<'scope>(&self, scope: &mut Scope<'scope, '_>, promise: j8framework::JsObject<'scope>, reason: Value<'scope>) {
        self.inner.unhandled_rejection(scope, promise, reason);
    }
}

pub struct Runtime<'p> {
    js: EventLoop<'p>,
}

impl<'p> Runtime<'p> {
    pub fn on<H: Host>(set: &EventLoopSet<'_, 'p>, executor: Executor<'p>) -> Result<Self, Error> {
        let wasm = WebAssembly::from(j8builtins::Builtins);
        let rt = Self { js: set.spawn(executor, &wasm) };
        rt.enter(|a| H::install(a));
        let mut preludes = Vec::new();
        H::preludes(&mut preludes);
        for (name, text) in preludes {
            let prelude = rt.js.eval(&Source { text, file: name }, ScriptKind::Shared)?;
            rt.js.call(|a| {
                let prelude = a.local(&prelude);
                if !a.is_callable(prelude) {
                    return Err(a.throw(ErrorKind::Type, &format!("{name}: a prelude is a function expression; j8 calls it with the native registry")));
                }
                Ok((prelude, vec![crate::Glue::natives(a).into()]))
            })?;
        }
        Ok(rt)
    }

    /// Call `name` on the native registry with one argument: how a host starts what its prelude put there. As `eval`, it returns once the microtasks
    /// have run, among them the imports the call started.
    pub fn call_native<A: for<'g> crate::IntoJs<'g> + Send>(&self, name: &str, arg: A) -> Result<ScopeGlobal<'p, ValueBrand>, Error> {
        self.js.call(|a| {
            let natives = crate::Glue::natives(a);
            let f = a.get_named(natives.into(), name)?;
            if !a.is_callable(f) {
                return Err(a.throw(ErrorKind::Type, &format!("the native registry has no function {name}")));
            }
            Ok((f, vec![arg.into_js(a)?]))
        })
    }

    /// Boot `text` as an entry module (`ScriptKind::Entry`): a self-contained module evaluated synchronously whose
    /// default export is called with the native registry. Its record is private, so no specifier reaches it and
    /// nothing script loads first can stand in for it. A returned promise that rejects is this call's error.
    pub fn boot_module(&self, text: &str, file: &str) -> Result<ScopeGlobal<'p, ValueBrand>, Error> {
        self.js.eval(&Source { text, file }, ScriptKind::Entry)
    }

    pub fn eval(&self, text: &str, file: &str) -> Result<ScopeGlobal<'p, ValueBrand>, Error> {
        self.js.eval(&Source { text, file }, ScriptKind::Classic)
    }

    pub fn eval_module(&self, text: &str, file: &str) -> Result<ScopeGlobal<'p, ValueBrand>, Error> {
        self.js.eval(&Source { text, file }, ScriptKind::Module)
    }

    pub fn enter<R: Send>(&self, f: impl for<'scope> FnOnce(&mut Scope<'scope, '_>) -> R + Send) -> R {
        self.js.enter(f)
    }

    pub fn text(&self, g: &ScopeGlobal<'p, ValueBrand>) -> String {
        self.enter(|a| {
            let v = a.local(g);
            a.to_string(v).map_or_else(|_| String::from("<ToString threw>"), |s| String::from(&**s))
        })
    }

    pub fn exception_text(&self) -> String {
        self.enter(|a| {
            let v = a.take_exception();
            let text = a.stack_text(v).map(|s| String::from(&**s));
            text.unwrap_or_else(|_| {
                let _ = a.take_exception();
                String::from("<ToString threw>")
            })
        })
    }

    pub fn set<V: for<'g> crate::IntoJs<'g> + Send>(&self, path: &str, value: V) -> Result<(), Error> {
        self.enter(|a| {
            let (holder, key) = path.rsplit_once('.').unwrap_or(("", path));
            let mut target: Value<'_> = a.context.global.into();
            for part in holder.split('.').filter(|p| !p.is_empty()) {
                target = a.get_named(target, part)?;
            }
            let Some(o) = target.as_object() else { return Err(a.throw(ErrorKind::Type, &format!("{holder} is not an object"))) };
            let v = value.into_js(a)?;
            o.define(a.mc, key, j8framework::Property::data(v));
            Ok(())
        })
    }

    pub fn run_until_idle(&self) -> Result<(), Error> {
        self.js.run()
    }

    pub fn interrupter(&self) -> j8executor::Interrupter<'p> {
        self.js.interrupter()
    }

    /// See [`EventLoop::set_meter`].
    pub fn set_meter(&self, meter: Option<Box<dyn crate::Meter + Send + 'p>>) {
        self.js.set_meter(meter);
    }

    pub fn purse(&self) -> crate::Purse {
        self.js.purse()
    }

    pub fn set_heap_limit(&self, limit: Option<NonZeroUsize>, callback: Option<HeapLimitCallback<'p>>) {
        self.js.set_heap_limit(limit, callback);
    }

    pub fn set_heap_room(&self, rooms: Option<HeapRoomCallback<'p>>) {
        self.js.set_heap_room(rooms);
    }

    pub fn heap_used(&self) -> usize {
        self.js.heap_used()
    }
}

#[macro_export]
macro_rules! runtime {
    (
        $(#[$meta:meta])* $vis:vis $name:ident $(: $parent:ty)? {
            $(globals: [$($global:ty),* $(,)?],)?
            $(modules: [$($module:ty),* $(,)?],)?
            $(natives: [$($native:ty),* $(,)?],)?
            $(prelude: $prelude:expr,)?
        }
    ) => {
        $(#[$meta])*
        $vis struct $name;

        impl $crate::Host for $name {
            fn install(a: &mut $crate::frame::Scope<'_, '_>) {
                $(<$parent as $crate::Host>::install(a);)?
                let global = a.context.global;
                $($(<$global as $crate::Install>::install_into(a, global);)*)?
                $($($crate::Glue::register_module::<$module>(a);)*)?
                $(
                    let natives = $crate::Glue::natives(a);
                    $(<$native as $crate::Install>::install_into(a, natives);)*
                )?
                let _ = global;
            }

            fn module_exports(specifier: &str) -> ::core::option::Option<::std::vec::Vec<::std::string::String>> {
                $($(
                    if let ::core::option::Option::Some(names) = $crate::Glue::module_exports::<$module>(specifier) {
                        return ::core::option::Option::Some(names);
                    }
                )*)?
                $(
                    if let ::core::option::Option::Some(names) = <$parent as $crate::Host>::module_exports(specifier) {
                        return ::core::option::Option::Some(names);
                    }
                )?
                let _ = specifier;
                ::core::option::Option::None
            }

            fn module_export<'scope>(a: &mut $crate::frame::Scope<'scope, '_>, specifier: &str, name: &str) -> ::core::option::Option<::core::result::Result<$crate::frame::Value<'scope>, $crate::frame::Error>> {
                $($(
                    if let ::core::option::Option::Some(value) = $crate::Glue::module_export::<$module>(a, specifier, name) {
                        return ::core::option::Option::Some(value);
                    }
                )*)?
                $(
                    if let ::core::option::Option::Some(value) = <$parent as $crate::Host>::module_export(a, specifier, name) {
                        return ::core::option::Option::Some(value);
                    }
                )?
                let _ = (a, specifier, name);
                ::core::option::Option::None
            }

            fn preludes(out: &mut ::std::vec::Vec<(&'static str, &'static str)>) {
                $(<$parent as $crate::Host>::preludes(out);)?
                $(out.push((::core::concat!("[", ::core::stringify!($name), " prelude]"), $prelude));)?
                let _ = out;
            }
        }

        impl $name {
            pub fn platform<P: $crate::frame::Platform>(inner: P) -> $crate::HostPlatform<$name, P> {
                $crate::HostPlatform::new(inner)
            }

            pub fn runtime<'p>(set: &$crate::EventLoopSet<'_, 'p>, executor: $crate::executor::Executor<'p>) -> ::core::result::Result<$crate::Runtime<'p>, $crate::frame::Error> {
                $crate::Runtime::on::<$name>(set, executor)
            }
        }
    };
}
