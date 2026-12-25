//! Classes: their scope, members, fields, private names and brands; `super`.

use alloc::sync::Arc;

use j8bytecode::{ClassBoilerplate, ClassMember, Constant, MemberKind, Op, Runtime, ScopeType};
use j8framework::Error;
use oxc_ast::ast::{Class, ClassElement, Expression, MethodDefinition, MethodDefinitionKind, PropertyKey};
use oxc_span::{GetSpan, Span};

use super::Compiler;
use crate::class_info::{ClassInfo, Private};
use crate::emit::{Label, Reg};
use crate::eval::EvalCaller;
use crate::flavor::{Body, Flavor, Kind};
use crate::scope::{Decls, Hidden, NEW_TARGET, THIS};

impl<'a> Compiler<'a, '_> {
    /// The key as a string when it is known statically.
    pub(super) fn static_name(&self, key: &'a PropertyKey<'a>, computed: bool) -> Option<&'a str> {
        if computed {
            return None;
        }
        match key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
            PropertyKey::StringLiteral(s) => s.value.as_str(),
            PropertyKey::NumericLiteral(n) => Some(self.alloc.alloc_str(ryu_js::Buffer::new().format(n.value))),
            PropertyKey::PrivateIdentifier(id) => Some(Hidden::private(self.alloc, id)),
            _ => None,
        }
    }

    pub(super) fn method_name(&self, key: &'a PropertyKey<'a>, computed: bool, kind: MethodDefinitionKind) -> &'a str {
        let Some(n) = self.static_name(key, computed) else { return "" };
        match kind {
            MethodDefinitionKind::Get => self.alloc.alloc_str(&format!("get {n}")),
            MethodDefinitionKind::Set => self.alloc.alloc_str(&format!("set {n}")),
            MethodDefinitionKind::Method | MethodDefinitionKind::Constructor => n,
        }
    }

    /// The pool index of a statically known key.
    pub(super) fn static_key(&mut self, key: &'a PropertyKey<'a>, computed: bool) -> Option<Result<u16, Error>> {
        if computed {
            return None;
        }
        Some(match key {
            PropertyKey::StaticIdentifier(id) => Ok(self.name(id.name.as_str())),
            PropertyKey::StringLiteral(s) => Ok(match s.value.as_str() {
                Some(t) => self.name(t),
                None => self.string_const(s.value),
            }),
            PropertyKey::NumericLiteral(n) => Ok(self.name(ryu_js::Buffer::new().format(n.value))),
            PropertyKey::PrivateIdentifier(id) => Err(self.unsupported(id.span, "private names")),
            _ => return None,
        })
    }

    /// `d = ` the class.
    pub(super) fn class(&mut self, c: &'a Class<'a>, inferred: &'a str, d: Reg) -> Result<(), Error> {
        let info = self.class_info(c)?;
        let decls = Decls::class_scope(c, self.alloc);
        for decl in &decls.0 {
            if decl.name.starts_with(['.', '#', '%']) {
                self.tables.captured.insert(decl.key);
            }
        }
        self.class_depth += 1;
        self.enter(&decls, ScopeType::ClassScope)?;
        self.classes.push(Arc::new(info));
        let r = self.class_members(c, inferred, d);
        self.classes.pop();
        self.leave();
        self.class_depth -= 1;
        r
    }

    fn class_info(&self, c: &'a Class<'a>) -> Result<ClassInfo<'a>, Error> {
        let mut info = ClassInfo { privates: Vec::new(), brands: [Hidden::brand(self.names_alloc(), c.span, false), Hidden::brand(self.names_alloc(), c.span, true)], brand: false, fields: false };
        for e in &c.body.body {
            match e {
                ClassElement::MethodDefinition(m) => {
                    let PropertyKey::PrivateIdentifier(id) = &m.key else { continue };
                    let name = Hidden::private(self.names_alloc(), id);
                    let statik = m.r#static;
                    info.brand |= !statik;
                    let (get, set) = (m.kind == MethodDefinitionKind::Get, m.kind == MethodDefinitionKind::Set);
                    match info.privates.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, Private::Accessor { get: g, set: s, .. })) => {
                            *g |= get;
                            *s |= set;
                        }
                        Some(_) => {}
                        None => info.privates.push((name, if get || set { Private::Accessor { statik, get, set } } else { Private::Method { statik } })),
                    }
                }
                ClassElement::PropertyDefinition(p) => {
                    info.fields |= !p.r#static;
                    if let PropertyKey::PrivateIdentifier(id) = &p.key {
                        info.privates.push((Hidden::private(self.names_alloc(), id), Private::Field));
                    }
                }
                ClassElement::StaticBlock(_) => {}
                e => return Err(self.unsupported(e.span(), "class element")),
            }
        }
        Ok(info)
    }

    fn class_method(&mut self, name: &str, m: &'a MethodDefinition<'a>, kind: Kind, statik: bool) -> Result<u32, Error> {
        let f = &m.value;
        let flavor = Flavor { statik, ..Flavor::from((&**f, kind)) };
        let body = f.body.as_ref().ok_or_else(|| self.unsupported(f.span, "a method without a body"))?;
        self.next_home = Some(if statik { Hidden::STATIC_HOME } else { Hidden::HOME });
        self.next_source = Some(self.method_definition_text(m));
        self.function(name, flavor, Some(Decls::this_key(f.span)), None, Some(&f.params), Body::Statements(&body.statements))
    }

    /// The source text of a method, without `static` and the comments after it.
    fn method_definition_text(&self, m: &MethodDefinition<'_>) -> Span {
        if !m.r#static {
            return m.span;
        }
        let text = self.src.text.get(m.span.start as usize..m.span.end as usize).unwrap_or_default();
        let mut rest = text.strip_prefix("static").unwrap_or(text);
        loop {
            let trimmed = rest.trim_start();
            rest = if let Some(c) = trimmed.strip_prefix("//") {
                c.find(['\n', '\r', '\u{2028}', '\u{2029}']).map_or("", |i| &c[i..])
            } else if let Some(c) = trimmed.strip_prefix("/*") {
                c.find("*/").map_or("", |i| &c[i + 2..])
            } else {
                break Span::new(m.span.end - u32::try_from(trimmed.len()).unwrap_or(0), m.span.end);
            };
        }
    }

    /// The position of the `(` of the arguments after `from`, for the position of a call.
    pub(super) fn arguments_start(&self, from: u32) -> u32 {
        let mut rest = self.src.text.get(from as usize..).unwrap_or_default();
        loop {
            let trimmed = rest.trim_start();
            rest = if let Some(c) = trimmed.strip_prefix("//") {
                c.find(['\n', '\r', '\u{2028}', '\u{2029}']).map_or("", |i| &c[i..])
            } else if let Some(c) = trimmed.strip_prefix("/*") {
                c.find("*/").map_or("", |i| &c[i + 2..])
            } else if let Some(c) = trimmed.strip_prefix("?.") {
                c
            } else {
                let at = self.src.text.len() - trimmed.len();
                return if trimmed.starts_with('(') { u32::try_from(at).unwrap_or(from) } else { from };
            };
        }
    }

    fn private_symbol(&mut self, create: Runtime, text: &str, binding: &'a str) {
        let t = self.temp();
        self.string(t, text);
        self.runtime(create, t, 1);
        self.store(binding, true, t);
        self.release(t);
    }

    fn static_prototype_check(&mut self, key: Reg) {
        let mut done = Label::default();
        let t = self.temp();
        self.string(t, "prototype");
        self.e().branch(Op::JumpIfNe, key.0, t.0, &mut done);
        self.runtime0(Runtime::ThrowStaticPrototypeError);
        self.bind(&mut done);
        self.release(t);
    }

    #[expect(clippy::too_many_lines, reason = "follows V8's BuildClassLiteral step by step")]
    fn class_members(&mut self, c: &'a Class<'a>, inferred: &'a str, d: Reg) -> Result<(), Error> {
        let name = c.id.as_ref().map_or(inferred, |id| id.name.as_str());
        let derived = c.heritage.is_some();
        let info = self.classes.last().expect("this class");
        let privates = info.privates.clone();
        let [brand_binding, static_brand_binding] = info.brands;
        let brand = info.brand;
        let static_brand = privates.iter().any(|(_, p)| matches!(p, Private::Method { statik: true } | Private::Accessor { statik: true, .. }));
        if brand {
            self.private_symbol(Runtime::CreatePrivateBrandSymbol, name, brand_binding);
        }
        if static_brand {
            self.private_symbol(Runtime::CreatePrivateBrandSymbol, name, static_brand_binding);
        }
        for e in &c.body.body {
            match e {
                ClassElement::PropertyDefinition(p) => {
                    if let PropertyKey::PrivateIdentifier(id) = &p.key {
                        let n = Hidden::private(self.alloc, id);
                        self.private_symbol(Runtime::CreatePrivateNameSymbol, n, n);
                    }
                }
                ClassElement::MethodDefinition(m) if matches!(m.kind, MethodDefinitionKind::Method) => {
                    if let PropertyKey::PrivateIdentifier(id) = &m.key {
                        let n = Hidden::private(self.alloc, id);
                        let f = self.class_method(n, m, Kind::Method, m.r#static)?;
                        let t = self.temp();
                        self.closure(t, f);
                        self.store(n, true, t);
                        self.release(t);
                    }
                }
                _ => {}
            }
        }
        let ctor = self.temp();
        // DefineClass(boilerplate, constructor, superclass, the computed keys and the methods…)
        let boilerplate = self.temp();
        let ctor_in_args = self.temp();
        let superclass = self.temp();
        match &c.heritage {
            Some(h) => self.expr(&h.expression, superclass)?,
            None => self.hole(superclass),
        }
        let kind = Kind::Constructor { derived };
        let f = match c.body.body.iter().find_map(|e| match e {
            ClassElement::MethodDefinition(m) if m.kind == MethodDefinitionKind::Constructor => Some(m),
            _ => None,
        }) {
            Some(m) => {
                self.next_home = Some(Hidden::HOME);
                self.next_source = Some(c.span);
                self.method(name, &m.value, kind)?
            }
            None => {
                self.next_home = Some(Hidden::HOME);
                self.next_source = Some(c.span);
                let this = Decls::this_key(Span::new(c.body.span.end.saturating_sub(1), c.body.span.end));
                self.function(name, kind.into(), Some(this), None, None, Body::DefaultConstructor { derived })?
            }
        };
        self.closure(ctor, f);
        self.mov(ctor_in_args, ctor);
        let mut members = Vec::new();
        let mut statics = false;
        for e in &c.body.body {
            match e {
                ClassElement::MethodDefinition(m) if m.kind != MethodDefinitionKind::Constructor && !matches!(m.key, PropertyKey::PrivateIdentifier(_)) => {
                    let key = match self.static_name(&m.key, m.computed) {
                        Some(n) => Some(n),
                        None => {
                            let k = self.temp();
                            self.property_key_into(&m.key, true, k)?;
                            if m.r#static {
                                self.static_prototype_check(k);
                            }
                            None
                        }
                    };
                    let (mkind, fkind) = match m.kind {
                        MethodDefinitionKind::Get => (MemberKind::Getter, Kind::Getter),
                        MethodDefinitionKind::Set => (MemberKind::Setter, Kind::Setter),
                        _ => (MemberKind::Method, Kind::Method),
                    };
                    let fname = self.method_name(&m.key, m.computed, m.kind);
                    let v = self.temp();
                    let n = self.class_method(fname, m, fkind, m.r#static)?;
                    self.closure(v, n);
                    members.push(ClassMember { name: key.map(Into::into), kind: mkind, statik: m.r#static });
                }
                ClassElement::PropertyDefinition(p) => {
                    statics |= p.r#static;
                    if p.computed && !matches!(p.key, PropertyKey::PrivateIdentifier(_)) {
                        let k = self.temp();
                        self.property_key_into(&p.key, true, k)?;
                        if p.r#static {
                            self.static_prototype_check(k);
                        }
                        self.store(Hidden::field_key(self.alloc, p.span), true, k);
                        members.push(ClassMember { name: None, kind: MemberKind::Field, statik: p.r#static });
                    }
                }
                ClassElement::StaticBlock(_) => statics = true,
                _ => {}
            }
        }
        let k = self.constant(Constant::Class(ClassBoilerplate { members }));
        self.load_const(boilerplate, k);
        let count = u16::try_from(self.mark() - u32::from(boilerplate.0)).map_err(|_| self.unsupported(c.span, "too many class members"))?;
        self.runtime(Runtime::DefineClass, boilerplate, count);
        self.store(Hidden::HOME, true, boilerplate);
        self.release(boilerplate);
        self.store(Hidden::STATIC_HOME, true, ctor);
        if c.id.is_some() {
            self.store(name, true, ctor);
        }
        for (n, p) in &privates {
            let Private::Accessor { statik, .. } = *p else { continue };
            let pair = self.temps(2);
            for (slot, want) in [(pair, MethodDefinitionKind::Get), (pair.offset(1), MethodDefinitionKind::Set)] {
                let found = c.body.body.iter().find_map(|e| match e {
                    ClassElement::MethodDefinition(m) if m.kind == want && matches!(&m.key, PropertyKey::PrivateIdentifier(id) if Hidden::private(self.alloc, id) == *n) => Some(m),
                    _ => None,
                });
                match found {
                    Some(m) => {
                        let fname = self.method_name(&m.key, false, m.kind);
                        let kind = if want == MethodDefinitionKind::Get { Kind::Getter } else { Kind::Setter };
                        let f = self.class_method(fname, m, kind, statik)?;
                        self.closure(slot, f);
                    }
                    None => self.null(slot),
                }
            }
            self.runtime(Runtime::CreatePrivateAccessors, pair, 2);
            self.store(n, true, pair);
            self.release(pair);
        }
        if static_brand {
            let key = self.temp();
            self.load(static_brand_binding, key);
            self.op(Op::DefineKeyed, ctor, ctor, key);
            self.release(key);
        }
        if self.classes.last().is_some_and(|i| i.fields) {
            self.next_home = Some(Hidden::HOME);
            let f = self.function("", Kind::Initializer { statik: false }.into(), Some(Decls::this_key(c.body.span)), None, None, Body::Fields { class: c, statik: false })?;
            let t = self.temp();
            self.closure(t, f);
            self.store(Hidden::FIELDS, true, t);
            self.release(t);
        }
        if statics {
            self.next_home = Some(Hidden::STATIC_HOME);
            let f = self.function("", Kind::Initializer { statik: true }.into(), Some(Decls::this_key(c.span)), None, None, Body::Fields { class: c, statik: true })?;
            let init = self.temp();
            self.closure(init, f);
            self.call_with(init, init, Some(ctor), &[]);
            self.release(init);
        }
        self.mov(d, ctor);
        self.release(ctor);
        Ok(())
    }

    /// The body of a field initializer: defines the fields (and runs the static blocks) on `this`.
    pub(super) fn fields(&mut self, class: &'a Class<'a>, statik: bool) -> Result<(), Error> {
        let this = self.temp();
        self.load(THIS, this);
        for e in &class.body.body {
            match e {
                ClassElement::PropertyDefinition(p) if p.r#static == statik => {
                    let fname = self.static_name(&p.key, p.computed);
                    let key = match &p.key {
                        PropertyKey::PrivateIdentifier(id) => Some(Hidden::private(self.alloc, id)),
                        _ if p.computed => Some(Hidden::field_key(self.alloc, p.span)),
                        _ => None,
                    };
                    let mark = self.mark();
                    let k = key.map(|binding| {
                        let k = self.temp();
                        self.load(binding, k);
                        k
                    });
                    let v = self.temp();
                    let anonymous = match &p.value {
                        Some(value) => {
                            match fname {
                                Some(n) => self.expr_named(value, n, v)?,
                                None => self.expr(value, v)?,
                            }
                            Self::anonymous_function(value)
                        }
                        None => {
                            self.undefined(v);
                            false
                        }
                    };
                    match k {
                        Some(k) => self.op(if anonymous && fname.is_none() { Op::DefineKeyedNamed } else { Op::DefineKeyed }, v, this, k),
                        None => self.define_named(v, this, fname.unwrap_or_default()),
                    }
                    self.release_to(mark);
                }
                ClassElement::StaticBlock(b) if statik => self.scoped(&Decls::static_block(&b.body), |c| c.statements(&b.body))?,
                _ => {}
            }
        }
        self.release(this);
        Ok(())
    }

    pub(super) fn anonymous_function(e: &Expression<'_>) -> bool {
        match e {
            Expression::FunctionExpression(f) => f.id.is_none(),
            Expression::ArrowFunctionExpression(_) => true,
            Expression::ClassExpression(c) => c.id.is_none(),
            Expression::ParenthesizedExpression(p) => Self::anonymous_function(&p.expression),
            _ => false,
        }
    }

    pub(super) fn private_kind(&self, name: &str) -> Option<Private> {
        self.classes.iter().rev().find_map(|c| c.privates.iter().find(|(n, _)| *n == name).map(|&(_, p)| p))
    }

    pub(super) fn brand_of(&self, name: &str, statik: bool) -> &'a str {
        let class = self.classes.iter().rev().find(|c| c.privates.iter().any(|(n, _)| *n == name));
        class.map_or("", |c| c.brands[usize::from(statik)])
    }

    /// Throws unless `obj` carries the brand of the class declaring `name`.
    fn brand_check(&mut self, obj: Reg, name: &str, statik: bool) {
        let brand = self.brand_of(name, statik);
        let b = self.temp();
        self.load(brand, b);
        self.op(Op::GetKeyed, b, obj, b);
        self.release(b);
    }

    /// `d = obj.#name`.
    pub(super) fn private_get(&mut self, obj: Reg, name: &'a str, d: Reg) {
        match self.private_kind(name) {
            Some(Private::Field) | None => {
                let k = self.temp();
                self.load(name, k);
                self.op(Op::GetKeyed, d, obj, k);
                self.release(k);
            }
            Some(Private::Method { statik }) => {
                self.brand_check(obj, name, statik);
                self.load(name, d);
            }
            Some(Private::Accessor { statik, get, .. }) => {
                self.brand_check(obj, name, statik);
                if !get {
                    self.throw_type_error(&format!("'{name}' was defined without a getter"));
                    return;
                }
                let getter = self.temp();
                self.load(name, getter);
                self.runtime(Runtime::LoadPrivateGetter, getter, 1);
                self.call_with(d, getter, Some(obj), &[]);
                self.release(getter);
            }
        }
    }

    /// `obj.#name = v`.
    pub(super) fn private_set(&mut self, obj: Reg, name: &'a str, v: Reg) {
        match self.private_kind(name) {
            Some(Private::Field) | None => {
                let key = self.temp();
                self.load(name, key);
                self.op(Op::SetKeyed, v, obj, key);
                self.release(key);
            }
            Some(Private::Method { statik }) => {
                self.brand_check(obj, name, statik);
                self.throw_type_error(&format!("Private method '{name}' is not writable"));
            }
            Some(Private::Accessor { statik, set, .. }) => {
                self.brand_check(obj, name, statik);
                if !set {
                    self.throw_type_error(&format!("'{name}' was defined without a setter"));
                    return;
                }
                let setter = self.temp();
                self.load(name, setter);
                self.runtime(Runtime::LoadPrivateSetter, setter, 1);
                self.call_with(setter, setter, Some(obj), &[v]);
                self.release(setter);
            }
        }
    }

    /// `d = ` the home object of the innermost method.
    pub(super) fn load_home(&mut self, d: Reg) {
        let home = self.frame().home.unwrap_or(Hidden::HOME);
        self.load(home, d);
    }

    /// `d = super.name` with `receiver` as `this`.
    pub(super) fn super_named_get(&mut self, receiver: Reg, name: &str, d: Reg) {
        let home = self.temp();
        self.load_home(home);
        let k = self.name(name);
        self.mov(d, receiver);
        self.op_n(Op::GetNamedSuper, d, home, k);
        self.release(home);
    }

    /// `d = super[key]` with `receiver` as `this`.
    pub(super) fn super_keyed_get(&mut self, receiver: Reg, key: Reg, d: Reg) {
        let args = self.temps(3);
        self.mov(args, receiver);
        self.load_home(args.offset(1));
        self.mov(args.offset(2), key);
        self.runtime(Runtime::LoadKeyedFromSuper, args, 3);
        self.mov(d, args);
        self.release(args);
    }

    pub(super) fn in_derived_constructor(&self) -> bool {
        self.eval_caller() == EvalCaller::Derived
    }

    fn in_inherited_eval(&self) -> bool {
        self.frames.iter().rev().find(|f| f.flavor.kind != Kind::Arrow).is_some_and(|f| f.eval)
    }

    /// After `super()`: `this = instance`, then the brand and the fields.
    pub(super) fn bind_this(&mut self, instance: Reg) {
        if self.in_inherited_eval() {
            let ctx = self.context();
            self.op(Op::InitializeLookupThis, instance, ctx, Reg(0));
            self.define_instance_brand(instance, Hidden::EVAL_BRAND, true);
            self.run_field_initializer(instance, Hidden::EVAL_FIELDS);
        } else {
            let t = self.temp();
            self.load_raw(THIS, t);
            self.e().wide(Op::CheckSuperNotCalled, t, 0);
            self.release(t);
            self.store(THIS, true, instance);
            self.instance_init(instance);
        }
    }

    pub(super) fn instance_init(&mut self, this: Reg) {
        let Some(info) = self.classes.last() else { return };
        let (brand, fields) = (info.brand, info.fields);
        let binding = info.brands[0];
        if brand {
            self.define_instance_brand(this, binding, false);
        }
        if fields {
            self.run_field_initializer(this, Hidden::FIELDS);
        }
    }

    fn define_instance_brand(&mut self, this: Reg, binding: &'a str, optional: bool) {
        let key = self.temp();
        let mut skip = Label::default();
        self.load(binding, key);
        if optional {
            self.branch_if(Op::JumpIfUndefined, key, &mut skip);
        }
        self.op(Op::DefineKeyed, this, this, key);
        self.bind(&mut skip);
        self.release(key);
    }

    fn run_field_initializer(&mut self, this: Reg, binding: &'a str) {
        let mut skip = Label::default();
        let init = self.temp();
        self.load(binding, init);
        self.branch_if(Op::JumpIfUndefined, init, &mut skip);
        self.call_with(init, init, Some(this), &[]);
        self.bind(&mut skip);
        self.release(init);
    }

    /// `(pair, new_target)`: `pair` is whether a default constructor chain already constructed the instance, `pair + 1`
    /// the instance or the constructor to call.
    pub(super) fn super_constructor(&mut self) -> (Reg, Reg) {
        let this_function = self.temp();
        if self.frame().flavor.kind == Kind::Arrow || self.in_inherited_eval() {
            self.load(Hidden::THIS_FUNCTION, this_function);
        } else {
            self.mov(this_function, Reg::CALLEE);
        }
        let new_target = self.temp();
        self.load(NEW_TARGET, new_target);
        let pair = self.temps(2);
        self.op(Op::FindConstructor, pair, this_function, new_target);
        (pair, new_target)
    }

    /// The body of a default derived constructor: `super(...arguments)`.
    pub(super) fn super_call_forward(&mut self) {
        let mark = self.mark();
        let (pair, new_target) = self.super_constructor();
        let instance = pair.offset(1);
        let mut done = Label::default();
        self.branch_if(Op::JumpIfTrue, pair, &mut done);
        self.e().wide(Op::CheckSuperConstructor, instance, 0);
        let w = self.temps(2);
        self.mov(w, instance);
        self.mov(w.offset(1), new_target);
        self.e().op3(Op::ConstructForward, instance.0, 0, w.0);
        self.bind(&mut done);
        self.bind_this(instance);
        self.release_to(mark);
    }
}
