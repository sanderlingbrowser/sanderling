use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{CodeKind, CodeSource, Error, ErrorKind, Native, ObjectKind, Property, Scope, Slot, Value};

use crate::{Args, Installer};

struct Functions;

impl Functions {
    fn dynamic<'scope>(a: &mut Scope<'scope, '_>, args: &[Value<'scope>], new_target: Value<'scope>, prefix: &str) -> Result<Value<'scope>, Error> {
        let (params, body) = match args.split_last() {
            Some((&body, params)) => (params, body),
            None => (&[][..], Value::Undefined),
        };
        let mut hidden = false;
        let mut params_text = Vec::with_capacity(params.len());
        for &p in params {
            let s = a.to_string(p)?;
            hidden |= s.lone_surrogates();
            params_text.push(s.source_text());
        }
        let body_text = match body.kind() {
            ValueKind::Undefined => String::new(),
            b => {
                let s = a.to_string(Value::from(b))?;
                hidden |= s.lone_surrogates();
                s.source_text()
            }
        };
        let src = alloc::format!("({prefix} anonymous({}\n) {{\n{body_text}\n}})", params_text.join(","));
        // The parameters must be some on their own too: what opens a comment in them may not end in the body.
        let params_only = params_text.join(",");
        if params_only.contains(['/', ')', '`', '"', '\'']) {
            let src = alloc::format!("({prefix} anonymous({params_only}\n) {{\n}})");
            let f = a.eval_text(&src, CodeKind::Eval, hidden)?;
            Self::whole(a, f, &src)?;
        }
        let given = (!args.is_empty()).then_some(body);
        a.platform.allow_code(a, &src[1..src.len() - 1], CodeSource::Function { parameters: params, texts: &params_text, body: given, body_text: &body_text })?;
        let f = a.eval_text(&src, CodeKind::Eval, hidden)?;
        if body_text.contains('}') {
            Self::whole(a, f, &src)?;
        }
        if let Some(fo) = f.as_object()
            && new_target != Value::Undefined
        {
            let fallback = fo.proto().unwrap_or(a.context.function_proto);
            let proto = a.proto_from_ctor(new_target, fallback)?;
            fo.set_proto(a.mc, Some(proto));
        }
        Ok(f)
    }

    /// Fails unless `f` is a function that is all of `src` but for the brackets around it: a text can close the function and begin another.
    fn whole<'scope>(a: &Scope<'scope, '_>, f: Value<'scope>, src: &str) -> Result<(), Error> {
        let invoke = a.invoke;
        match f.as_object().and_then(|o| o.closure()).and_then(|c| invoke.source_text(&c)) {
            Some(text) if text.len() == src.len() - 2 => Ok(()),
            _ => Err(a.throw(ErrorKind::Syntax, "Unexpected token '}'")),
        }
    }

    fn function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "function")
    }

    fn generator_function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "function*")
    }

    fn async_function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "async function")
    }

    fn async_generator_function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "async function*")
    }

    fn eval<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let value = args.at(0);
        let code = match value.kind() {
            ValueKind::Object(o) => a.platform.code_for_eval(a, o)?.map(ValueKind::String),
            _ => None,
        };
        match code.unwrap_or(value.kind()) {
            ValueKind::String(s) => {
                let src = s.source_text();
                a.platform.allow_code(a, &src, CodeSource::Eval { direct: false, value })?;
                let hidden = s.lone_surrogates();
                a.gc_safe.set(true);
                a.eval_text(&src, CodeKind::Eval, hidden)
            }
            v => Ok(Value::from(v)),
        }
    }
}

impl<'scope> Installer<'_, 'scope> {
    pub(crate) fn functions(&mut self) {
        let r = self.context;
        let ctor = self.constructor("Function", Functions::function, r.function_proto, 1);
        let kinds: [(&str, j8framework::NativeFn, j8framework::JsObject<'scope>, Option<j8framework::JsObject<'scope>>); 3] = [
            ("GeneratorFunction", Functions::generator_function, r.generator_function_proto, Some(r.generator_proto)),
            ("AsyncFunction", Functions::async_function, r.async_function_proto, None),
            ("AsyncGeneratorFunction", Functions::async_generator_function, r.async_generator_function_proto, Some(r.async_generator_proto)),
        ];
        for (name, f, proto, instances) in kinds {
            let c = r.named_native(self.mc, f, name, 1);
            if let ObjectKind::Native(n) = &mut c.borrow_mut(self.mc).kind {
                n.constructor = true;
            }
            let fixed = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: false };
            c.define(self.mc, "prototype", fixed(proto.into()));
            c.set_proto(self.mc, Some(ctor));
            proto.define(self.mc, "constructor", Property { writable: false, ..Property::hidden(c.into()) });
            if let Some(i) = instances {
                proto.define(self.mc, "prototype", Property { writable: false, ..Property::hidden(i.into()) });
                i.define(self.mc, "constructor", Property { writable: false, ..Property::hidden(proto.into()) });
            }
        }
        r.eval.borrow_mut(self.mc).kind = ObjectKind::Native(Native::function(Functions::eval));
        r.name_function(self.mc, r.eval, "eval", Some(1));
        r.global.define(self.mc, "eval", Property::hidden(r.eval.into()));
    }
}
