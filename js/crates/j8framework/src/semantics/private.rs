use crate::ValueKind;
use core::hash::BuildHasher;
use core::sync::atomic::{AtomicU64, Ordering};
use std::hash::RandomState;

use crate::ScopeLocal;

use crate::{Error, ErrorKind, JsObject, JsSymbol, ObjectKind, Property, Scope, Slot, SymbolData, Value};

impl<'scope> Scope<'scope, '_> {
    /// The private name that `key` is, if it is one.
    #[inline]
    pub fn private_key(key: Value<'scope>) -> Option<JsSymbol<'scope>> {
        match key.kind() {
            ValueKind::Symbol(s) if s.private => Some(s),
            _ => None,
        }
    }

    /// A new private name that reads as `label`.
    pub fn private_name(&self, label: &str) -> JsSymbol<'scope> {
        // The numbers of the first are never twice the same, and nobody can know those of the second.
        static LAST: AtomicU64 = AtomicU64::new(0);
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        let secret = RandomState::new().hash_one(number);
        let description = alloc::format!("{label}{}{number:x}.{secret:x}", SymbolData::APART);
        self.mc.alloc(SymbolData { description: Some(description.into()), private: true })
    }

    fn private_label(key: JsSymbol<'scope>) -> &'scope str {
        ScopeLocal::get(key).label().unwrap_or("#")
    }

    fn private_holder(&self, obj: Value<'scope>, key: JsSymbol<'scope>, verb: &str) -> Result<JsObject<'scope>, Error> {
        match obj.kind() {
            ValueKind::Object(o) => Ok(o),
            _ => Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot {verb} private member {} from a non-object", Self::private_label(key)))),
        }
    }

    fn private_lookup(o: JsObject<'scope>, key: JsSymbol<'scope>) -> Option<Property<'scope>> {
        if let Some(slot) = o.private_slot(key) {
            return Some(Property { slot: o.props().slot(slot), enumerable: false, writable: true, configurable: true });
        }
        o.borrow().privates.iter().find_map(|&(k, p)| ScopeLocal::ptr_eq(k, key).then_some(p))
    }

    /// Which of the properties of `o` the private field `key` is, if it is one of them, and they are where its shape says.
    pub fn private_slot(o: JsObject<'scope>, key: JsSymbol<'scope>) -> Option<usize> {
        if o.props().is_dict() { None } else { o.private_slot(key) }
    }

    /// Gives `o` the private field `key`, if it is an object that has these among its properties, and may get one more. Says which it is.
    pub fn add_private_field(&self, o: JsObject<'scope>, key: JsSymbol<'scope>, value: Value<'scope>) -> Option<usize> {
        if !o.has_private_slots() || o.non_extensible() || Self::private_lookup(o, key).is_some() {
            return None;
        }
        o.push_private(self.mc, key.description.as_deref()?, value);
        Some(o.props().len() - 1)
    }

    /// The getter, or the `setter`, that a class has for `accessor x`, whose value is under the private name `key`.
    pub fn auto_accessor(&self, key: Value<'scope>, setter: bool, name: &str) -> JsObject<'scope> {
        fn slot(f: JsObject<'_>) -> JsSymbol<'_> {
            match &f.borrow().kind {
                ObjectKind::NativeClosure(c) => Scope::private_key(c.slots[0]).expect("made with one"),
                _ => unreachable!("such a function"),
            }
        }
        fn get<'g>(a: &mut Scope<'g, '_>, f: JsObject<'g>, this: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, Error> {
            let key = slot(f);
            a.private_get(this, key)
        }
        fn set<'g>(a: &mut Scope<'g, '_>, f: JsObject<'g>, this: Value<'g>, args: &[Value<'g>]) -> Result<Value<'g>, Error> {
            let key = slot(f);
            a.private_set(this, key, args.first().copied().unwrap_or_default())?;
            Ok(Value::Undefined)
        }
        let kind = ObjectKind::NativeClosure(crate::NativeClosure { f: if setter { set } else { get }, slots: alloc::vec![key], constructor: false, constant: false, quiet: None });
        let f = crate::ObjectData { kind, proto: Some(self.context.function_proto), ..crate::ObjectData::default() }.alloc(self.mc);
        self.context.name_function(self.mc, f, name, Some(u32::from(setter)));
        f
    }

    pub fn private_get(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>) -> Result<Value<'scope>, Error> {
        let o = self.private_holder(obj, key, "read")?;
        if let Some(v) = o.private_field(key) {
            return Ok(v);
        }
        match Self::private_lookup(o, key).map(|p| p.slot) {
            Some(Slot::Data(v)) => Ok(v),
            Some(Slot::Accessor { get: Some(g), .. }) => self.call(g.into(), obj, &[]),
            Some(Slot::Accessor { get: None, .. }) => Err(self.throw(ErrorKind::Type, &alloc::format!("'{}' was defined without a getter", Self::private_label(key)))),
            None => Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot read private member {} from an object whose class did not declare it", Self::private_label(key)))),
        }
    }

    pub fn private_set(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>, value: Value<'scope>) -> Result<(), Error> {
        let o = self.private_holder(obj, key, "write")?;
        if o.set_private_field(self.mc, key, value) {
            return Ok(());
        }
        match Self::private_lookup(o, key) {
            Some(Property { slot: Slot::Data(_), .. }) => Err(self.throw(ErrorKind::Type, &alloc::format!("Private method {} is not writable", Self::private_label(key)))),
            Some(Property { slot: Slot::Accessor { set: Some(s), .. }, .. }) => self.call(s.into(), obj, &[value]).map(drop),
            Some(Property { slot: Slot::Accessor { set: None, .. }, .. }) => Err(self.throw(ErrorKind::Type, &alloc::format!("'{}' was defined without a setter", Self::private_label(key)))),
            None => Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot write private member {} to an object whose class did not declare it", Self::private_label(key)))),
        }
    }

    pub(crate) fn private_define(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>, prop: Property<'scope>) -> Result<(), Error> {
        let o = self.private_holder(obj, key, "define")?;
        let existing = Self::private_lookup(o, key);
        if existing.is_none() && o.non_extensible() {
            return Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot define private field {} on a non-extensible object", Self::private_label(key))));
        }
        let merged = match (existing, prop.slot) {
            (None, _) => prop,
            (Some(Property { slot: Slot::Accessor { get, set }, .. }), Slot::Accessor { get: g2, set: s2 }) if (get.is_none() || g2.is_none()) && (set.is_none() || s2.is_none()) => {
                Property { slot: Slot::Accessor { get: get.or(g2), set: set.or(s2) }, ..prop }
            }
            _ => return Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot initialize {} twice on the same object", Self::private_label(key)))),
        };
        if let Slot::Data(v) = merged.slot
            && self.add_private_field(o, key, v).is_some()
        {
            return Ok(());
        }
        let mut d = o.borrow_mut(self.mc);
        match d.privates.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, key)) {
            Some((_, p)) => *p = merged,
            None => d.privates.push((key, merged)),
        }
        Ok(())
    }

    pub(crate) fn private_has(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>) -> Result<bool, Error> {
        match obj.kind() {
            ValueKind::Object(o) => Ok(Self::private_lookup(o, key).is_some()),
            _ => {
                let what = self.describe(obj);
                Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot use 'in' operator to search for '{}' in {what}", Self::private_label(key))))
            }
        }
    }
}
