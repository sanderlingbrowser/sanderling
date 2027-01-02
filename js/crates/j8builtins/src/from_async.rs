//! `Array.fromAsync`: one long wait for one value after the other, so it is written as what it is, an async function.

use alloc::vec::Vec;

use j8framework::{CodeKind, Error, ErrorKind, JsObject, NativeClosure, ObjectData, ObjectKind, Scope, Value};

use crate::{Args, Installer};

const SOURCE: &str = include_str!("from_async.js");

struct FromAsync;

impl FromAsync {
    fn call<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        a.call(args.at(0), args.at(1), args.get(2..).unwrap_or_default())
    }

    fn is_constructor<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.is_constructor(args.at(0)).into())
    }

    fn define<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let (Some(o), Some(at)) = (args.at(0).as_object(), args.at(1).as_number()) {
            a.create_index(o, at, args.at(2))?;
        }
        Ok(Value::Undefined)
    }

    fn to_object<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.to_object(args.at(0))?.into())
    }

    fn to_length<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.to_length(args.at(0))?.into())
    }

    fn fail<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let text = a.to_string(args.at(0))?;
        Err(a.throw(ErrorKind::Type, &text))
    }

    /// The async function, made when it is needed first and then kept with `this_function`.
    fn body<'scope>(a: &mut Scope<'scope, '_>, this_function: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        if let ObjectKind::NativeClosure(c) = &this_function.borrow().kind
            && let Some(&made) = c.slots.first()
        {
            return Ok(made);
        }
        let make = a.eval_text(SOURCE, CodeKind::Eval, false)?;
        let helpers = [Self::call, Self::is_constructor, Self::define, Self::to_object, Self::to_length, Self::fail].map(|f: j8framework::NativeFn| a.context.named_native(a.mc, f, "", 0));
        let mut args: Vec<Value<'scope>> = alloc::vec![a.context.symbols.async_iterator.into(), a.context.symbols.iterator.into()];
        args.extend(helpers.map(Value::from));
        let made = a.call(make, Value::Undefined, &args)?;
        if let ObjectKind::NativeClosure(c) = &mut this_function.borrow_mut(a.mc).kind {
            c.slots.push(made);
        }
        Ok(made)
    }

    fn from_async<'scope>(a: &mut Scope<'scope, '_>, this_function: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let body = Self::body(a, this_function)?;
        a.call(body, Value::Undefined, &[this, args.at(0), args.at(1), args.at(2)])
    }
}

impl<'scope> Installer<'_, 'scope> {
    /// `Array.fromAsync`, on `array`.
    pub(crate) fn from_async(&self, array: JsObject<'scope>) {
        let kind = ObjectKind::NativeClosure(NativeClosure { f: FromAsync::from_async, slots: Vec::new(), constructor: false, constant: false, quiet: None });
        let f = ObjectData { kind, proto: Some(self.context.function_proto), ..ObjectData::default() }.alloc(self.mc);
        self.context.name_function(self.mc, f, "fromAsync", Some(1));
        self.set(array, "fromAsync", f.into());
    }
}
