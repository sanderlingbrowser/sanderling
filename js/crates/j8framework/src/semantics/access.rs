//! Making objects, and reading, writing and deleting their properties.

use super::errors::ErrorKind;
use super::numbers::{IndexText, index_of_number, index_of_str, number_text};
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Descriptor, Error, JsObject, JsString, JsSymbol, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, Slot, Value};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

impl<'scope> Scope<'scope, '_> {
    pub fn object(&self) -> JsObject<'scope> {
        ObjectData::ordinary(self.mc, Some(self.context.object_proto), 0)
    }

    pub fn object_with(&self, capacity: usize) -> JsObject<'scope> {
        ObjectData::ordinary(self.mc, Some(self.context.object_proto), capacity)
    }

    pub fn array(&self, items: Vec<Value<'scope>>) -> JsObject<'scope> {
        self.array_from_slice(&items)
    }

    pub fn array_from_slice(&self, items: &[Value<'scope>]) -> JsObject<'scope> {
        let o = ObjectData::array(self.mc, self.context.array_proto);
        if !items.is_empty() {
            o.elements().replace(self.mc, items);
        }
        o
    }

    pub(super) fn proto_of(&self, v: Value<'scope>) -> Option<JsObject<'scope>> {
        match v.kind() {
            ValueKind::String(_) => Some(self.context.string_proto),
            ValueKind::Number(_) => Some(self.context.number_proto),
            ValueKind::Bool(_) => Some(self.context.boolean_proto),
            ValueKind::Symbol(_) => Some(self.context.symbol_proto),
            ValueKind::BigInt(_) => Some(self.context.bigint_proto),
            ValueKind::Object(o) => Some(o),
            ValueKind::Undefined | ValueKind::Null | ValueKind::Uninit => None,
        }
    }

    pub fn get_key(&mut self, holder: Value<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        if holder.is_nullish() {
            let k = self.key_text(key);
            return Err(self.nullish_error(holder, "read", &k));
        }
        if let (ValueKind::String(s), Key::Str(k)) = (holder.kind(), key) {
            if k == "length" {
                return Ok(f64::from(u32::try_from(s.utf16_len()).unwrap_or(u32::MAX)).into());
            }
            if let Some(i) = index_of_str(k)
                && let Some(u) = s.code_unit(i as usize)
            {
                return Ok(self.unit_string(u).into());
            }
        }
        match self.proto_of(holder) {
            Some(o) => self.object_get(o, key, receiver),
            None => Ok(Value::Undefined),
        }
    }

    pub fn object_get(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        let mut cur = o;
        loop {
            let fast = cur.has_ordinary_properties().then(|| (cur.own_slot(self.mc, key), cur.proto()));
            match fast {
                Some((Some(p), _)) => {
                    return match p.slot {
                        Slot::Data(v) => Ok(v),
                        Slot::Accessor { get: Some(g), .. } => self.call(g.into(), receiver, &[]),
                        Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                    };
                }
                Some((None, Some(proto))) => {
                    cur = proto;
                    continue;
                }
                Some((None, None)) => return Ok(Value::Undefined),
                None => {}
            }
            if let Some(by) = cur.exotic() {
                return by.get(self, cur, key, receiver);
            }
            if let Some(parts) = self.proxy_parts(cur) {
                let (t, h) = parts?;
                return self.proxy_get(t, h, key, receiver);
            }
            if let Some(i) = Self::typed_numeric(cur, key) {
                return Ok(self.typed_get(cur, i).unwrap_or_default());
            }
            if let (Some(b), Key::Str(k)) = (Self::namespace_export(cur, key), key) {
                return match b {
                    Some(b) => self.binding_value(b, k),
                    None => Ok(Value::Undefined),
                };
            }
            if let Some(p) = self.get_own_property(cur, key)? {
                return match p.slot {
                    Slot::Data(v) => Ok(v),
                    Slot::Accessor { get: Some(g), .. } => self.call(g.into(), receiver, &[]),
                    Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                };
            }
            match self.get_prototype_of(cur)? {
                Some(n) => cur = n,
                None => return Ok(Value::Undefined),
            }
        }
    }

    pub fn get(&mut self, holder: Value<'scope>, key: &str, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key(holder, Key::Str(key), receiver)
    }

    pub fn get_named(&mut self, target: Value<'scope>, key: &str) -> Result<Value<'scope>, Error> {
        self.get_key(target, Key::Str(key), target)
    }

    pub fn property_key(&mut self, key: Value<'scope>) -> Result<JsString<'scope>, Error> {
        self.to_string(key)
    }

    pub fn get_symbol(&mut self, holder: Value<'scope>, key: JsSymbol<'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key(holder, Key::Sym(key), receiver)
    }

    pub fn set_key(&mut self, target: Value<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            let k = self.key_text(key);
            return Err(self.nullish_error(target, "set", &k));
        }
        match self.proto_of(target) {
            Some(o) => self.object_set(o, key, value, receiver),
            None => Ok(false),
        }
    }

    pub fn object_set(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
        let mut cur = o;
        let found = loop {
            let fast = cur.has_ordinary_properties().then(|| (cur.own_slot(self.mc, key), cur.proto()));
            match fast {
                Some((Some(p), _)) => break Some(p),
                Some((None, Some(proto))) => {
                    cur = proto;
                    continue;
                }
                Some((None, None)) => break None,
                None => {}
            }
            if let Some(by) = cur.exotic() {
                return by.set(self, cur, key, value, receiver);
            }
            if let Some(parts) = self.proxy_parts(cur) {
                let (t, h) = parts?;
                return self.proxy_set(t, h, key, value, receiver);
            }
            if matches!(cur.borrow().kind, ObjectKind::ModuleNamespace(_)) {
                return Ok(false);
            }
            if let Some(i) = Self::typed_numeric(cur, key) {
                if Self::typed_is_immutable(cur) {
                    return Ok(false);
                }
                if matches!(receiver.kind(), ValueKind::Object(r) if ScopeLocal::ptr_eq(r, cur)) {
                    self.typed_set(cur, i, value)?;
                    return Ok(true);
                }
                if !Self::typed_has(cur, i) {
                    return Ok(true);
                }
            }
            if let Some(p) = self.get_own_property(cur, key)? {
                break Some(p);
            }
            match self.get_prototype_of(cur)? {
                Some(n) => cur = n,
                None => break None,
            }
        };
        match found {
            Some(Property { slot: Slot::Accessor { set: Some(s), .. }, .. }) => {
                self.call(s.into(), receiver, &[value])?;
                return Ok(true);
            }
            Some(Property { slot: Slot::Accessor { set: None, .. }, .. } | Property { writable: false, .. }) => return Ok(false),
            _ => {}
        }
        let Some(r) = receiver.as_object() else { return Ok(false) };
        if let Some(done) = r.borrow_mut(self.mc).ordinary_put(key, value) {
            return Ok(done);
        }
        match self.get_own_property(r, key)? {
            Some(Property { slot: Slot::Accessor { .. }, .. } | Property { writable: false, .. }) => Ok(false),
            Some(_) => self.define_own_property(r, key, Descriptor::value(value)),
            None => self.create_data_property(r, key, value),
        }
    }

    pub(crate) fn try_set_symbol(&mut self, target: Value<'scope>, key: JsSymbol<'scope>, value: Value<'scope>) -> Result<bool, Error> {
        self.set_key(target, Key::Sym(key), value, target)
    }

    pub fn has_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_has(target, k);
        }
        let Some(o) = target.as_object() else {
            let what = match key.kind() {
                ValueKind::Symbol(_) => String::from("a symbol"),
                k => format!("'{}'", &**self.to_string(k.into())?),
            };
            let t = self.to_string(target)?;
            return Err(self.throw(ErrorKind::Type, &format!("Cannot use 'in' operator to search for {what} in {}", &**t)));
        };
        let k = self.to_property_key(key)?;
        self.has_key(o, k.key())
    }

    pub fn has_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        let mut cur = o;
        loop {
            if let Some(by) = cur.exotic() {
                return by.has(self, cur, key);
            }
            if let Some(parts) = self.proxy_parts(cur) {
                let (t, h) = parts?;
                return self.proxy_has(t, h, key);
            }
            if let Some(i) = Self::typed_numeric(cur, key) {
                return Ok(Self::typed_has(cur, i));
            }
            if let Some(b) = Self::namespace_export(cur, key) {
                return Ok(b.is_some());
            }
            if self.get_own_property(cur, key)?.is_some() {
                return Ok(true);
            }
            match self.get_prototype_of(cur)? {
                Some(n) => cur = n,
                None => return Ok(false),
            }
        }
    }

    pub fn delete_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            let k = self.to_string(key)?;
            return Err(self.nullish_error(target, "delete", &k));
        }
        let k = self.to_property_key(key)?;
        self.delete_key(target, k.key())
    }

    pub(crate) fn delete_key(&mut self, target: Value<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            let k = self.key_text(key);
            return Err(self.nullish_error(target, "delete", &k));
        }
        let o = self.to_object(target)?;
        self.delete_property(o, key)
    }

    pub fn define_keyed(&mut self, o: JsObject<'scope>, key: Value<'scope>, prop: Property<'scope>) -> Result<(), Error> {
        if let (ValueKind::Number(x), Property { slot: Slot::Data(v), enumerable: true, writable: true, configurable: true }) = (key.kind(), prop)
            && let Some(i) = index_of_number(x)
            && o.write_index(self.mc, i, v)
        {
            return Ok(());
        }
        if let Some(k) = Self::private_key(key) {
            return self.private_define(o.into(), k, prop);
        }
        let k = self.to_property_key(key)?;
        self.define_key(o, k.key(), prop)
    }

    pub fn define_accessor_keyed(&mut self, o: JsObject<'scope>, key: Value<'scope>, f: JsObject<'scope>, setter: bool, enumerable: bool) -> Result<(), Error> {
        let k = self.to_property_key(key)?;
        let (mut get, mut set) = match o.borrow().own_slot(self.mc, k.key()).map(|p| p.slot) {
            Some(Slot::Accessor { get, set }) => (get, set),
            _ => (None, None),
        };
        *(if setter { &mut set } else { &mut get }) = Some(f);
        o.borrow_mut(self.mc).store(k.key(), Property { slot: Slot::Accessor { get, set }, enumerable, writable: true, configurable: true });
        Ok(())
    }

    pub fn get_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<Value<'scope>, Error> {
        if let ValueKind::Symbol(k) = key.kind() {
            if k.private {
                return self.private_get(target, k);
            }
            return self.get_symbol(target, k, target);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && o.is_array()
            && let Some(i) = index_of_number(x)
            && let Some(v) = o.elements().get(i as usize)
        {
            return Ok(v);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && !o.is_plain()
            && let Some((k, view)) = Self::typed_array(o)
        {
            return Ok(self.typed_load(k, &view, x + 0.0).unwrap_or_default());
        }
        if let (ValueKind::String(s), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(u) = index_of_number(x).and_then(|i| s.code_unit(i as usize))
        {
            return Ok(self.unit_string(u).into());
        }
        if target.is_nullish() {
            let k = self.to_string(key)?;
            return Err(self.nullish_error(target, "read", &k));
        }
        if let (ValueKind::Object(_), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
        {
            return self.get_named(target, IndexText::new(i).as_str());
        }
        let k = self.to_property_key(key)?;
        self.get_key(target, k.key(), target)
    }

    pub(crate) fn try_set_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>) -> Result<bool, Error> {
        if let (ValueKind::Object(o), Some(i)) = (target.kind(), index_of_str(key))
            && o.write_index(self.mc, i, value)
        {
            return Ok(true);
        }
        self.set_key(target, Key::Str(key), value, target)
    }

    pub fn set_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>) -> Result<(), Error> {
        if self.try_set_named(target, key, value)? { Ok(()) } else { Err(self.set_failure(target, key)) }
    }

    pub(crate) fn try_set_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> Result<bool, Error> {
        if let ValueKind::Symbol(k) = key.kind() {
            return self.try_set_symbol(target, k, value);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
            && o.write_index(self.mc, i, value)
        {
            return Ok(true);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some((k, view)) = Self::typed_array(o)
        {
            if let ValueKind::Number(v) = value.kind()
                && !k.is_bigint()
            {
                return Ok(self.typed_store_number(k, &view, x + 0.0, v));
            }
            if Self::typed_is_immutable(o) {
                return Ok(false);
            }
            self.typed_set(o, x + 0.0, value)?;
            return Ok(true);
        }
        if target.is_nullish() {
            let k = self.to_string(key)?;
            return Err(self.nullish_error(target, "set", &k));
        }
        if let (ValueKind::Object(_), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
        {
            return self.try_set_named(target, IndexText::new(i).as_str(), value);
        }
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.try_set_symbol(target, k, value),
            PropertyKey::String(k) => self.try_set_named(target, &k, value),
        }
    }

    pub fn set_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> Result<(), Error> {
        if self.try_set_keyed(target, key, value)? {
            Ok(())
        } else {
            let k = match key.kind() {
                ValueKind::Symbol(s) => self.symbol_descriptive(s),
                k => self.to_string(k.into())?,
            };
            Err(self.read_only(&k))
        }
    }

    pub fn put_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if strict { self.set_named(target, key, value) } else { self.try_set_named(target, key, value).map(drop) }
    }

    pub fn put_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_set(target, k, value);
        }
        if strict { self.set_keyed(target, key, value) } else { self.try_set_keyed(target, key, value).map(drop) }
    }

    pub fn define(&mut self, o: JsObject<'scope>, key: &str, prop: Property<'scope>) -> Result<(), Error> {
        self.define_key(o, Key::Str(key), prop)
    }

    pub(crate) fn define_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, prop: Property<'scope>) -> Result<(), Error> {
        if self.define_own_property(o, key, prop.into())? {
            Ok(())
        } else {
            let k = self.key_text(key);
            Err(self.throw(ErrorKind::Type, &format!("Cannot define property {k}, object is not extensible")))
        }
    }

    pub fn has_property(&mut self, target: Value<'scope>, key: &str) -> Result<bool, Error> {
        let Some(o) = target.as_object() else {
            let what = self.to_string(target)?;
            return Err(self.throw(ErrorKind::Type, &format!("Cannot use 'in' operator to search for '{key}' in {}", &**what)));
        };
        self.has_key(o, Key::Str(key))
    }

    pub fn delete(&mut self, target: Value<'scope>, key: &str) -> Result<bool, Error> {
        self.delete_key(target, Key::Str(key))
    }

    pub fn length_of_array_like(&mut self, o: Value<'scope>) -> Result<f64, Error> {
        if let Some(x) = o.as_object()
            && let Some(n) = x.array_length()
        {
            return Ok(f64::from(n));
        }
        let len = self.get_named(o, "length")?;
        self.to_length(len)
    }

    pub(crate) fn index_key(i: f64) -> String {
        String::from(&*number_text(i))
    }

    /// A native loop over an array-like (indexOf, join, reverse and the like) runs no script, yet may walk up to
    /// 2^53 − 1 indices. Every index access that misses the elements comes here first and is paid for: a terminating
    /// isolate stops the loop.
    #[inline]
    fn awake_for_index(&self) -> Result<(), Error> {
        self.work(1)
    }

    pub fn get_index(&mut self, o: Value<'scope>, i: f64) -> Result<Value<'scope>, Error> {
        if let Some(x) = o.as_object()
            && matches!(x.borrow().kind, ObjectKind::TypedArray(..))
        {
            return Ok(self.typed_get(x, i).unwrap_or_default());
        }
        if let Some(x) = o.as_object()
            && x.is_array()
            && let Some(n) = index_of_number(i)
            && let Some(v) = x.elements().get(n as usize)
        {
            return Ok(v);
        }
        self.awake_for_index()?;
        self.get_named(o, &Self::index_key(i))
    }

    pub fn set_index(&mut self, o: Value<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        if let (ValueKind::Object(x), Some(n)) = (o.kind(), index_of_number(i))
            && x.write_index(self.mc, n, v)
        {
            return Ok(());
        }
        self.awake_for_index()?;
        self.set_named(o, &Self::index_key(i), v)
    }

    pub fn has_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<bool, Error> {
        if o.is_array()
            && let Some(n) = index_of_number(i)
            && (n as usize) < o.elements().len()
        {
            return Ok(true);
        }
        self.awake_for_index()?;
        self.has_key(o, Key::Str(&Self::index_key(i)))
    }

    pub fn present_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<Option<Value<'scope>>, Error> {
        if o.is_array()
            && let Some(n) = index_of_number(i)
            && let Some(v) = o.elements().get(n as usize)
        {
            return Ok(Some(v));
        }
        if self.has_index(o, i)? { self.get_index(o.into(), i).map(Some) } else { Ok(None) }
    }

    /// Moves `count` elements of `o` from index `from` on to `to`, if it is an array that has all of them.
    pub fn move_elements(&mut self, o: JsObject<'scope>, from: f64, to: f64, count: f64) -> Result<bool, Error> {
        let (Some(from), Some(to), Some(count)) = (index_of_number(from), index_of_number(to), index_of_number(count)) else { return Ok(false) };
        self.work_on(count as usize)?;
        Ok(o.move_elements(self.mc, from, to, count))
    }

    pub fn delete_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<(), Error> {
        self.awake_for_index()?;
        let k = Self::index_key(i);
        if self.delete_property(o, Key::Str(&k))? { Ok(()) } else { Err(self.throw(ErrorKind::Type, &format!("Cannot delete property '{k}' of {}", "[object Array]"))) }
    }

    pub fn create_index(&mut self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        if let Some(n) = index_of_number(i) {
            let append = !o.non_extensible() && !o.length_readonly() && (o.sparse_length() <= n || !o.digit_keys());
            if o.is_array() {
                let (at, items) = (n as usize, o.elements());
                if at < items.len() {
                    items.set(self.mc, at, v);
                    return Ok(());
                }
                if at == items.len() && append {
                    items.push(self.mc, v);
                    return Ok(());
                }
            }
        }
        self.create_data_property_or_throw(o, Key::Str(&Self::index_key(i)), v)
    }

    pub fn is_array(&mut self, v: Value<'scope>) -> Result<bool, Error> {
        let Some(o) = v.as_object() else { return Ok(false) };
        if o.is_array() {
            return Ok(true);
        }
        if let Some(parts) = self.proxy_parts(o) {
            let (t, _) = parts?;
            return self.is_array(t.into());
        }
        Ok(o.exotic().is_some_and(|by| by.is_array(o)))
    }

    /// Whether `target` has no properties yet and may get the shape of `from`, which has the same prototype.
    fn takes_shape_of(&self, target: JsObject<'scope>, from: JsObject<'scope>) -> bool {
        let same = match (target.proto(), from.proto()) {
            (Some(x), Some(y)) => ScopeLocal::ptr_eq(x, y),
            _ => false,
        };
        same && target.has_ordinary_properties() && target.props().shape().is_none() && !target.props().is_dict() && !target.non_extensible()
    }

    /// Gives `target` a property as a literal does, if it is an ordinary object where that takes no more than writing it.
    fn define_plainly(&self, target: JsObject<'scope>, key: &str, v: Value<'scope>) -> bool {
        if !target.has_ordinary_properties() || target.non_extensible() {
            return false;
        }
        match target.position(key) {
            Some(i) => !target.props().is_dict() && target.props().attrs(i) == crate::Attrs::PLAIN && target.props().write_data(self.mc, i, v),
            None => {
                target.define(self.mc, key, Property::data(v));
                true
            }
        }
    }

    /// Does what `Object.assign` does for one source, if both are ordinary objects and it takes no more than writing the values. If not, it may have
    /// written some of them, which doing it again does not change.
    pub fn assign_plainly(&self, to: JsObject<'scope>, from: JsObject<'scope>) -> bool {
        if !from.has_ordinary_properties() || from.has_symbols() || !to.has_ordinary_properties() || to.non_extensible() || ScopeLocal::ptr_eq(to, from) {
            return false;
        }
        let (Some(shape), Some(above)) = (from.props().assigned_shape(), to.proto()) else { return false };
        let shape = shape.get().get();
        // Where a setter could be, or something that is read-only
        if above.proto().is_some() || !above.has_ordinary_properties() || (0..shape.len()).any(|i| above.position(shape.key(i)).is_some()) {
            return false;
        }
        let value = |i: usize| from.props().read_data(i).unwrap_or_default();
        if self.takes_shape_of(to, from) {
            to.fill(self.mc, shape.handle(self.mc), (0..shape.len()).map(|i| Slot::Data(value(i))));
            return true;
        }
        (0..shape.len()).all(|i| match to.position(shape.key(i)) {
            Some(at) => !to.props().is_dict() && to.props().attrs(at).writable() && to.props().write_data(self.mc, at, value(i)),
            None => {
                to.define(self.mc, shape.key(i), Property::data(value(i)));
                true
            }
        })
    }

    /// The names and values of an object's own enumerable properties, in order, if it is an ordinary one where finding them runs no code.
    pub fn own_enumerable_data(&self, o: JsObject<'scope>) -> Option<Vec<(Value<'scope>, Value<'scope>)>> {
        let names = self.own_enumerable_array(o)?;
        let shape = o.props().shape_ref()?;
        let mut all = Vec::with_capacity(shape.len());
        for i in (0..shape.len()).filter(|&i| shape.attrs(i).enumerable()) {
            all.push((names.elements().get(all.len())?, o.props().read_data(i)?));
        }
        Some(all)
    }

    pub fn copy_data(&mut self, target: JsObject<'scope>, src: Value<'scope>, exclude: &[JsString<'scope>]) -> Result<(), Error> {
        if src.is_nullish() {
            return Ok(());
        }
        let from = self.to_object(src)?;
        if from.has_ordinary_properties() && !from.has_symbols() && target.is_plain() && !core::ptr::eq(ScopeLocal::get(from), ScopeLocal::get(target)) {
            let props = from.props();
            if exclude.is_empty()
                && let Some(shape) = props.assigned_shape()
                && self.takes_shape_of(target, from)
            {
                target.fill(self.mc, shape, (0..props.len()).map(|i| Slot::Data(props.read_data(i).unwrap_or_default())));
                return Ok(());
            }
            // A getter could change what comes after it. The values of a dictionary are elsewhere
            if !props.is_dict() && (0..props.len()).all(|i| !props.attrs(i).enumerable() || props.read_data(i).is_some()) {
                let shape = props.shape_ref();
                for (i, key) in shape.into_iter().flat_map(|shape| (0..shape.len()).map(|i| (i, shape.key(i)))) {
                    if props.attrs(i).enumerable() && !exclude.iter().any(|e| ***e == *key) {
                        let v = props.read_data(i).unwrap_or_default();
                        if !self.define_plainly(target, key, v) {
                            self.create_data_property_or_throw(target, Key::Str(key), v)?;
                        }
                    }
                }
                return Ok(());
            }
        }
        for k in self.own_property_keys(from)? {
            if let PropertyKey::String(s) = k
                && exclude.iter().any(|e| ***e == **s)
            {
                continue;
            }
            let key = k.key();
            if self.get_own_property(from, key)?.is_some_and(|p| p.enumerable) {
                let v = self.get_key(from.into(), key, from.into())?;
                self.create_data_property_or_throw(target, key, v)?;
            }
        }
        Ok(())
    }

    pub fn create_this(&mut self, new_target: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = match (self.get_named(new_target, "prototype")?).kind() {
            ValueKind::Object(p) => p,
            _ => self.context.object_proto,
        };
        Ok(ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(self.mc))
    }
}
