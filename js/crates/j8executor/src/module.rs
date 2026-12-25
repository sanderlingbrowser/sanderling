use alloc::string::String;
use alloc::vec::Vec;
use j8compiler::Compile;

use j8framework::{Closure, Env, Error, ErrorKind, ImportName, JsObject, ModuleFingerprint, ModuleKind, ModuleLoad, ModuleStatus, ObjectData, Resolution, ResolvedBinding, Scope, Value};

use crate::Executor;

pub const EVAL_FILE: &str = "[eval]";
const SOURCE_URL: &str = "//# sourceURL=";

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '$' || c == '_' || c.is_alphabetic()) && chars.all(|c| c == '$' || c == '_' || c.is_alphanumeric())
}

struct ResolvingGuard<'a>(&'a core::cell::Cell<bool>);

impl Drop for ResolvingGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// `import()` and `import.meta` for an embedder that loads modules itself. The first number of a script's functions names it.
#[derive(Clone, Copy, Default)]
pub struct ModuleHooks {
    /// `import(specifier, options)` in the script whose first function is given: its promise.
    pub import: Option<for<'scope, 'x> fn(&mut Scope<'scope, 'x>, u32, Value<'scope>, Value<'scope>) -> Result<Value<'scope>, Error>>,
    /// Fills a new `import.meta` object.
    pub meta: Option<for<'scope, 'x> fn(&mut Scope<'scope, 'x>, u32, JsObject<'scope>) -> Result<(), Error>>,
}

impl Executor<'_> {
    /// Compiles a module and adds it to the realm, without loading what it imports. The embedder gives those in `ModuleRecord::requested`
    /// before it calls [`Executor::link`]. Returns its number in the realm and its main function.
    pub fn create_module(&self, a: &mut Scope<'_, '_>, file: &str, text: j8framework::ScriptText) -> Result<(u32, j8framework::FuncId), Error> {
        let (unit, info) = <j8bytecode::Unit as Compile>::compile_module_lazily(&text, file, self.debug_info())?;
        Ok(self.create_compiled_module(a, file, text, unit, info.into()))
    }

    /// As [`Executor::create_module`], for one the embedder has compiled.
    pub fn create_compiled_module(
        &self,
        a: &mut Scope<'_, '_>,
        file: &str,
        text: j8framework::ScriptText,
        unit: j8bytecode::Unit,
        info: alloc::sync::Arc<j8framework::ModuleInfo>,
    ) -> (u32, j8framework::FuncId) {
        self.add_module(a, unit, info, file, text, None, ModuleKind::Entry)
    }

    pub fn load_module(&self, a: &mut Scope<'_, '_>, path: &str, text: &str) -> Result<u32, Error> {
        self.load_module_source(a, path, text, None, ModuleKind::Source)
    }

    /// Load a host's entry module (`ScriptKind::Entry`) as a new private record, whatever is loaded at `path`.
    pub fn load_entry(&self, a: &mut Scope<'_, '_>, path: &str, text: &str) -> Result<u32, Error> {
        self.load_module_source(a, path, text, None, ModuleKind::Entry)
    }

    /// The record a load of `path` as `kind` shares. Entry records are never shared, and a path loaded as one kind
    /// cannot be loaded as another: a host module cannot be replaced by source, nor source by a host module.
    fn loaded(a: &mut Scope<'_, '_>, path: &str, kind: ModuleKind) -> Result<Option<u32>, Error> {
        if kind == ModuleKind::Entry {
            return Ok(None);
        }
        let found = a.modules().iter().enumerate().find(|(_, m)| m.kind != ModuleKind::Entry && **m.path == *path).map(|(i, m)| (i, m.kind));
        match found {
            None => Ok(None),
            Some((i, existing)) if existing == kind => Ok(Some(u32::try_from(i).unwrap_or(u32::MAX))),
            Some(_) => Err(a.throw(ErrorKind::Type, &alloc::format!("{path} is already loaded as a {} module", if kind == ModuleKind::Host { "source" } else { "host" }))),
        }
    }

    fn load_module_source(&self, a: &mut Scope<'_, '_>, path: &str, text: &str, source_fingerprint: Option<ModuleFingerprint>, kind: ModuleKind) -> Result<u32, Error> {
        if self.resolving.get() {
            return Err(a.throw(ErrorKind::Type, "cannot re-enter module loading while resolving a module specifier"));
        }
        if let Some(i) = Self::loaded(a, path, kind)? {
            return Ok(i);
        }
        let shared = j8framework::ScriptText::from(text);
        let (module, info) = match &self.cache {
            Some(cache) => cache.module(&j8framework::Source { text, file: path }, self.debug_info())?,
            None => <j8bytecode::Unit as Compile>::compile_module_lazily(&shared, path, self.debug_info()).map(|(m, info)| (m, alloc::sync::Arc::new(info)))?,
        };
        if kind == ModuleKind::Entry && !info.requests.is_empty() {
            return Err(a.throw(ErrorKind::Syntax, &alloc::format!("{path}: an entry module is self-contained; its static imports would be modules script can load first")));
        }
        let mark = a.modules().len();
        let (index, _) = self.add_module(a, module, alloc::sync::Arc::clone(&info), path, shared, source_fingerprint, kind);
        let mut requested = Vec::with_capacity(info.requests.len());
        for spec in &info.requests {
            let loaded = self.request_module(a, path, spec).and_then(|load| self.load_request(a, load));
            match loaded {
                Ok(dep) => requested.push(dep),
                Err(e) => {
                    self.rollback_modules(a, mark);
                    return Err(e);
                }
            }
        }
        a.update_module(index, |r| r.requested = requested);
        Ok(index)
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of a module")]
    fn add_module(
        &self,
        a: &mut Scope<'_, '_>,
        module: j8bytecode::Unit,
        info: alloc::sync::Arc<j8framework::ModuleInfo>,
        path: &str,
        text: j8framework::ScriptText,
        source_fingerprint: Option<ModuleFingerprint>,
        kind: ModuleKind,
    ) -> (u32, j8framework::FuncId) {
        let main = self.load(a.mc, module, path, text);
        let env = Env::context(usize::from(info.slots), Value::Undefined, None, self.function(main).body().scope, None).alloc(a.mc);
        for &s in &info.lexical {
            Env::set(env, a.mc, usize::from(s), Value::Uninit);
        }
        let function = self.function_object(a, Closure::new(main, Some(env)));
        let record = j8framework::ModuleRecord {
            path: a.string(path),
            kind,
            source_fingerprint,
            env,
            info: alloc::sync::Arc::clone(&info),
            main,
            code: self.function(main).code(),
            function,
            status: ModuleStatus::Linked,
            error: None,
            evaluation: j8framework::Evaluation::default(),
            async_parents: Vec::new(),
            capability: None,
            requested: Vec::new(),
            imports: Vec::new(),
            namespace: None,
            meta: None,
        };
        let index = a.push_module(record);
        self.module_of.borrow_mut().insert(main.0 - j8bytecode::Unit::MAIN, index);
        (index, main)
    }

    fn request_module(&self, a: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<ModuleLoad, Error> {
        let mc = a.mc;
        let request_context = mc.stash::<j8framework::ContextBrand>(a.context);
        let last_match: core::cell::Cell<Option<(u32, j8framework::FuncId)>> = core::cell::Cell::new(None);
        let platform = a.platform;
        let result = {
            let _guard = ResolvingGuard(&self.resolving);
            self.resolving.set(true);
            platform.load_module_with_cache(a, referrer, specifier, &|path, fingerprint| {
                let ctx = mc.fetch(&request_context);
                let found = ctx
                    .module_table()
                    .iter()
                    .enumerate()
                    .find(|(_, m)| m.kind == ModuleKind::Source && **m.path == *path && m.source_fingerprint.as_ref() == Some(fingerprint))
                    .and_then(|(index, m)| u32::try_from(index).ok().map(|id| (id, m.main)));
                last_match.set(found);
                found.map(|(id, _)| id)
            })
        };
        let expected = mc.fetch(&request_context);
        drop(request_context);
        if !j8framework::ScopeLocal::ptr_eq(expected, a.context) {
            a.context = expected;
            return Err(a.throw(ErrorKind::Type, "module resolver cannot switch realms"));
        }
        match result? {
            ModuleLoad::Cached(index) => {
                let valid =
                    last_match.get().is_some_and(|(matched_id, matched_main)| matched_id == index && usize::try_from(index).is_ok_and(|i| a.modules().get(i).is_some_and(|r| r.main == matched_main)));
                if !valid {
                    return Err(a.module_not_found(referrer, specifier));
                }
                Ok(ModuleLoad::Cached(index))
            }
            load => Ok(load),
        }
    }

    fn load_request(&self, a: &mut Scope<'_, '_>, load: ModuleLoad) -> Result<u32, Error> {
        match load {
            ModuleLoad::Cached(index) => Ok(index),
            ModuleLoad::Source { path, text, fingerprint } => self.load_module_source(a, &path, &text, fingerprint, ModuleKind::Source),
            ModuleLoad::Host { path, exports } => self.load_host_module(a, &path, &exports),
        }
    }

    /// A module whose exports the host binds from Rust (`ModuleLoad::Host`). Its record comes from a body that only
    /// declares the bindings and never runs; each binding gets `Platform::host_module`'s value as the record is made.
    fn load_host_module(&self, a: &mut Scope<'_, '_>, path: &str, exports: &[String]) -> Result<u32, Error> {
        if let Some(i) = Self::loaded(a, path, ModuleKind::Host)? {
            return Ok(i);
        }
        let mut text = String::new();
        for (i, name) in exports.iter().enumerate() {
            if name != "default" && !is_identifier(name) {
                return Err(a.throw(ErrorKind::Type, &alloc::format!("{path}: '{name}' is not an export name a host module can have")));
            }
            if exports[..i].contains(name) {
                return Err(a.throw(ErrorKind::Type, &alloc::format!("{path}: '{name}' is exported twice")));
            }
            let _ = core::fmt::Write::write_fmt(&mut text, format_args!("let ${i};export{{${i} as {name}}};"));
        }
        let mark = a.modules().len();
        let index = self.load_module_source(a, path, &text, None, ModuleKind::Host)?;
        if (index as usize) < mark {
            return Ok(index);
        }
        let platform = a.platform;
        let (info, env) = {
            let record = &a.modules()[index as usize];
            (alloc::sync::Arc::clone(&record.info), record.env)
        };
        for (name, slot) in &info.local_exports {
            match platform.host_module(a, path, name) {
                Ok(value) => Env::set(env, a.mc, usize::from(*slot), value),
                Err(e) => {
                    self.rollback_modules(a, mark);
                    return Err(e);
                }
            }
        }
        a.update_module(index, |r| r.status = ModuleStatus::Evaluated);
        Ok(index)
    }

    fn rollback_modules(&self, a: &mut Scope<'_, '_>, mark: usize) {
        let mods = a.modules();
        if mods.len() > mark {
            let mut map = self.module_of.borrow_mut();
            for r in &mods[mark..] {
                map.remove(&(r.main.0 - j8bytecode::Unit::MAIN));
            }
            for (_, code) in self.code.iter().filter(|(weak, _)| !weak.is_cleared()) {
                // SAFETY: it is there.
                if let Some(prepared) = unsafe { code.get::<super::Loaded>() }.prepared.get() {
                    prepared.module.set(None);
                }
            }
            drop(mods);
            a.truncate_modules(mark);
        }
    }

    pub fn link(a: &mut Scope<'_, '_>, m: u32, seen: &mut Vec<u32>) -> Result<(), Error> {
        if seen.contains(&m) {
            return Ok(());
        }
        seen.push(m);
        let (info, requested, path, done) = {
            let r = &a.modules()[m as usize];
            (alloc::sync::Arc::clone(&r.info), r.requested.clone(), String::from(&**r.path), r.imports.len() == r.info.imports.len() && !r.info.imports.is_empty())
        };
        for &r in &requested {
            Self::link(a, r, seen)?;
        }
        if done {
            return Ok(());
        }
        let mut imports = Vec::with_capacity(info.imports.len());
        for e in &info.imports {
            let target = requested[e.request];
            let b = match &e.name {
                ImportName::Namespace => ResolvedBinding::Namespace(target),
                ImportName::Named(n) => match a.resolve_export(target, n, &mut Vec::new()) {
                    Resolution::Found(b) => b,
                    Resolution::NotFound => return Err(Error::Syntax(alloc::format!("{path}: The requested module '{}' does not provide an export named '{n}'", info.requests[e.request]), None)),
                    Resolution::Ambiguous => return Err(Error::Syntax(alloc::format!("{path}: The requested module '{}' contains conflicting star exports for name '{n}'", info.requests[e.request]), None)),
                },
            };
            imports.push(b);
        }
        for (name, _, _) in &info.indirect_exports {
            if !matches!(a.resolve_export(m, name, &mut Vec::new()), Resolution::Found(_)) {
                return Err(Error::Syntax(alloc::format!("{path}: cannot resolve export '{name}'"), None));
            }
        }
        a.update_module(m, |r| r.imports = imports);
        Ok(())
    }

    pub fn load_script(&self, mc: &j8framework::Mutation<'_>, module: j8bytecode::Unit, file: &str, text: j8framework::ScriptText) -> j8framework::FuncId {
        let main = self.load(mc, module, file, text);
        self.script_files.borrow_mut().insert(main.0 - j8bytecode::Unit::MAIN, file.into());
        main
    }

    pub fn source_url(src: &str) -> Option<&str> {
        let at = src.rfind(SOURCE_URL)? + SOURCE_URL.len();
        let url = src[at..].split(char::is_whitespace).next()?;
        (!url.is_empty()).then_some(url)
    }

    pub fn referrer(&self, a: &Scope<'_, '_>, base: u32) -> String {
        match self.module_index(base) {
            Some(m) => String::from(&**a.modules()[m as usize].path),
            None => self.script_files.borrow().get(&base).cloned().unwrap_or_default(),
        }
    }

    pub fn module_index(&self, base: u32) -> Option<u32> {
        self.module_of.borrow().get(&base).copied()
    }

    pub fn import_value<'scope>(&self, a: &mut Scope<'scope, '_>, known: &core::cell::Cell<Option<u32>>, base: u32, index: u16) -> Result<Value<'scope>, Error> {
        let Some(m) = known.get().or_else(|| self.module_index(base)) else { return Err(a.throw(ErrorKind::Reference, "import binding outside a module")) };
        known.set(Some(m));
        let b = a.modules()[m as usize].imports[usize::from(index)];
        a.binding_value(b, "import")
    }

    pub fn import_meta<'scope>(&self, a: &mut Scope<'scope, '_>, base: u32) -> Result<Value<'scope>, Error> {
        let Some(m) = self.module_index(base) else { return Err(a.throw(ErrorKind::Syntax, "Cannot use 'import.meta' outside a module")) };
        let meta = a.modules()[m as usize].meta;
        if let Some(meta) = meta {
            return Ok(meta.into());
        }
        let meta = ObjectData::default().alloc(a.mc);
        let url = a.modules()[m as usize].path;
        a.update_module(m, |r| r.meta = Some(meta));
        match self.module_hooks.get().meta {
            Some(hook) => hook(a, base, meta)?,
            None => meta.set(a.mc, "url", url.into()),
        }
        Ok(meta.into())
    }

    pub fn import<'scope>(&self, a: &mut Scope<'scope, '_>, path: &str, text: &str) -> Result<JsObject<'scope>, Error> {
        let module = self.load_module(a, path, text)?;
        Self::import_loaded(a, module)
    }

    fn import_loaded<'scope>(a: &mut Scope<'scope, '_>, module: u32) -> Result<JsObject<'scope>, Error> {
        Self::link(a, module, &mut Vec::new())?;
        let promise = a.new_promise();
        a.enqueue_job(j8framework::Job::Import { module, promise });
        Ok(promise)
    }

    /// Load and evaluate an ES module synchronously, returning its namespace object (`require(esm)`).
    /// A graph with top-level `await` cannot finish synchronously and throws a `TypeError`.
    pub fn require_module<'scope>(&self, a: &mut Scope<'scope, '_>, path: &str, text: &str) -> Result<JsObject<'scope>, Error> {
        let mark = a.modules().len();
        let module = match self.load_module(a, path, text) {
            Ok(m) => m,
            Err(e) => return Err(a.raise(e)),
        };
        if let Err(e) = Self::link(a, module, &mut Vec::new()) {
            self.rollback_modules(a, mark);
            return Err(a.raise(e));
        }
        a.evaluate_module_sync(module)
    }

    pub fn dynamic_import<'scope>(&self, a: &mut Scope<'scope, '_>, referrer: &str, specifier: Value<'scope>) -> Result<Value<'scope>, Error> {
        let r = (|| -> Result<JsObject<'scope>, Error> {
            if self.resolving.get() {
                return Err(a.throw(ErrorKind::Type, "cannot re-enter module loading while resolving a module specifier"));
            }
            let spec = String::from(&**a.to_string(specifier)?);
            let load = self.request_module(a, referrer, &spec)?;
            let module = self.load_request(a, load)?;
            Self::import_loaded(a, module)
        })();
        let reason = match r.map_err(|e| a.raise(e)) {
            Ok(promise) => return Ok(promise.into()),
            Err(Error::Exception) => a.take_exception(),
            Err(e) => return Err(e),
        };
        let promise = a.new_promise();
        a.reject_promise(promise, reason);
        Ok(promise.into())
    }
}
