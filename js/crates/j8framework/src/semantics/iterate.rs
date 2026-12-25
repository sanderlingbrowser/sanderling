//! Iterators (ECMA-262 7.4) and lists.

use super::errors::ErrorKind;
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Error, IterKind, IteratorState, JsObject, JsString, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, Slot, Value};
use alloc::format;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, crate::Collect)]
#[collect(no_drop)]
pub struct IterRecord<'scope> {
    pub iterator: Value<'scope>,
    pub next: Value<'scope>,
}

impl<'scope> Scope<'scope, '_> {
    /// A call with more takes memory without end.
    pub const MOST_ARGUMENTS: f64 = 16_777_216.0;

    pub fn list_from_array_like(&mut self, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        if v.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "CreateListFromArrayLike called on non-object"));
        }
        let len = self.length_of_array_like(v)?;
        if len > Self::MOST_ARGUMENTS {
            return Err(self.throw(ErrorKind::Range, "Invalid array length"));
        }
        let mut out = Vec::new();
        let mut i = 0.0;
        while i < len {
            out.push(self.get_index(v, i)?);
            i += 1.0;
        }
        Ok(out)
    }

    pub fn get_iterator(&mut self, v: Value<'scope>) -> Result<IterRecord<'scope>, Error> {
        let iterator = self.iterator_object(v)?;
        let next = self.get_named(iterator, "next")?;
        Ok(IterRecord { iterator, next })
    }

    pub fn iterator_object(&mut self, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.iterator_object_or(v, || None)
    }

    /// As [`Self::iterator_object`]; `name` says what the source calls `v`, for an error.
    pub fn iterator_object_or(&mut self, v: Value<'scope>, name: impl FnOnce() -> Option<alloc::string::String>) -> Result<Value<'scope>, Error> {
        let method = if v.is_nullish() { Value::Undefined } else { self.get_symbol(v, self.context.symbols.iterator, v)? };
        if !self.is_callable(method) {
            if let Some(name) = name() {
                return Err(self.throw(ErrorKind::Type, &format!("{name} is not iterable")));
            }
            let what = match v.kind() {
                ValueKind::Symbol(s) => self.symbol_descriptive(s),
                _ => self.to_string(v)?,
            };
            return Err(self.throw(ErrorKind::Type, &format!("{} is not iterable", &**what)));
        }
        let iterator = self.call(method, v, &[])?;
        if iterator.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "Result of the Symbol.iterator method is not an object"));
        }
        Ok(iterator)
    }

    pub fn array_iter_step(&mut self, o: JsObject<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let ObjectKind::Iterator(IteratorState::Array { target, index, kind }) = o.borrow().kind else {
            return Err(self.throw(ErrorKind::Type, "next method called on an incompatible receiver"));
        };
        let Some(target) = target else { return Ok(None) };
        let finished = index >= self.iterated_length(target)?;
        if let ObjectKind::Iterator(IteratorState::Array { target, index, .. }) = &mut o.borrow_mut(self.mc).kind {
            if finished {
                *target = None;
            } else {
                *index += 1;
            }
        }
        if finished {
            return Ok(None);
        }
        #[expect(clippy::cast_precision_loss, reason = "the length is far below 2^53")]
        let i = Value::Number(index as f64);
        Ok(Some(match kind {
            IterKind::Keys => i,
            IterKind::Values => self.iterated_element(target, index)?,
            IterKind::Entries => {
                let v = self.get_keyed(target, i)?;
                self.array(alloc::vec![i, v]).into()
            }
        }))
    }

    /// How far an array iterator goes through `target` as it is now.
    fn iterated_length(&mut self, target: Value<'scope>) -> Result<usize, Error> {
        let len = match target.kind() {
            ValueKind::Object(t) => {
                if let Some((kind, view)) = Self::typed_array(t) {
                    return Self::view_length(&view, kind.size()).ok_or_else(|| self.throw(ErrorKind::Type, "Cannot perform this operation on a detached or out-of-bounds TypedArray"));
                }
                (t.is_array() && t.sparse_length() == 0).then(|| t.elements().len())
            }
            _ => None,
        };
        if let Some(len) = len {
            return Ok(len);
        }
        if let Some((kind, view)) = target.as_object().and_then(Self::typed_array) {
            return Self::view_length(&view, kind.size()).ok_or_else(|| self.throw(ErrorKind::Type, "Cannot perform %ArrayIteratorPrototype%.next on a detached ArrayBuffer"));
        }
        let len = self.get_named(target, "length")?;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "NaN and what is below 0 are to be 0")]
        Ok(self.to_number(len)? as usize)
    }

    fn iterated_element(&mut self, target: Value<'scope>, index: usize) -> Result<Value<'scope>, Error> {
        #[expect(clippy::cast_precision_loss, reason = "the length is far below 2^53")]
        match target.as_object().filter(|t| t.is_array()).and_then(|t| t.elements().get(index)) {
            Some(v) => Ok(v),
            None => self.get_keyed(target, Value::Number(index as f64)),
        }
    }

    /// Whether nothing would show that the iteration of `v` goes without an iterator: `v` is an array or a typed array, and what scripts can
    /// replace on the way to its elements is what it was.
    pub fn iterates_plainly(&self, v: Value<'scope>) -> bool {
        let c = self.context;
        let Some(o) = v.as_object().filter(|o| !o.has_symbols()) else { return false };
        if o.is_array() {
            return o.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, c.array_proto)) && self.walks_arrays();
        }
        self.is_typed_plainly(o) && self.starts_with(c.typed_array_proto, c.typed_makers.get().map(|[values, _]| values)) && self.steps_plainly()
    }

    /// As [`Self::iterates_plainly`], and if `v` is an array, `walk` knows from now on that others like it are.
    pub fn walks_plainly(&self, v: Value<'scope>, walk: &crate::Walk) -> bool {
        let plain = self.iterates_plainly(v);
        if plain && v.as_object().is_some_and(|o| o.is_array()) {
            walk.keep(self.context.array_proto, self.context.array_iterator_proto);
        }
        plain
    }

    /// Whether `proto` has `own` as its `Symbol.iterator`.
    fn starts_with(&self, proto: JsObject<'scope>, own: Option<JsObject<'scope>>) -> bool {
        let symbol = self.context.symbols.iterator;
        let state = proto.borrow();
        let f = state.symbols.iter().find(|(k, _)| ScopeLocal::ptr_eq(*k, symbol)).map(|(_, p)| &p.slot);
        match (f, own) {
            (Some(Slot::Data(f)), Some(own)) => f.as_object().is_some_and(|f| ScopeLocal::ptr_eq(f, own)),
            _ => false,
        }
    }

    /// Whether the iterators of arrays have the `next` they were made with.
    fn steps_plainly(&self) -> bool {
        let c = self.context;
        let next = c.known_shapes.next(self.mc, c.array_iterator_proto).and_then(|next| next.as_object());
        next.zip(c.builtin_nexts.get()[0]).is_some_and(|(next, b)| ScopeLocal::ptr_eq(next, b.next))
    }

    /// As [`Scope::iterates_plainly`], for an array without anything of its own.
    fn walks_arrays(&self) -> bool {
        let c = self.context;
        self.starts_with(c.array_proto, *c.array_values.get()) && self.steps_plainly()
    }

    /// Whether `o` is a typed array that is not out of bounds and finds symbols where it did when it was made, in the prototype of all typed arrays.
    fn is_typed_plainly(&self, o: JsObject<'scope>) -> bool {
        let c = self.context;
        let Some((kind, view)) = Self::typed_array(o) else { return false };
        let own = c.typed_protos[kind as usize];
        o.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, own))
            && !own.has_symbols()
            && own.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, c.typed_array_proto))
            && Self::view_length(&view, kind.size()).is_some()
    }

    /// Whether nothing would show that a method of the typed array `o` makes its result without asking `o.constructor[Symbol.species]`: that is what
    /// it was, and is the constructor of this realm.
    pub fn makes_typed_plainly(&self, o: JsObject<'scope>) -> bool {
        let c = self.context;
        let (Some((kind, _)), Some([_, species])) = (Self::typed_array(o), *c.typed_makers.get()) else { return false };
        let (proto, ctor, all) = (c.typed_protos[kind as usize], c.typed_ctors[kind as usize], c.typed_array_ctor);
        self.is_typed_plainly(o)
            && (o.props().is_empty() || o.own_slot(self.mc, Key::Str("constructor")).is_none())
            && matches!(proto.own_slot(self.mc, Key::Str("constructor")).map(|p| p.slot), Some(Slot::Data(f)) if f.as_object().is_some_and(|f| ScopeLocal::ptr_eq(f, ctor)))
            && !ctor.has_symbols()
            && ctor.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, all))
            && matches!(all.own_slot(self.mc, Key::Sym(c.symbols.species)).map(|p| p.slot), Some(Slot::Accessor { get: Some(f), .. }) if ScopeLocal::ptr_eq(f, species))
    }

    /// Whether nothing would show that a method of the array `o` makes its result without asking `o.constructor[Symbol.species]`: that is what it was.
    pub fn makes_plainly(&self, o: JsObject<'scope>) -> bool {
        let c = self.context;
        let Some([array, species]) = *c.array_makers.get() else { return false };
        o.is_array()
            && o.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, c.array_proto))
            && (o.props().is_empty() || o.own_slot(self.mc, Key::Str("constructor")).is_none())
            && matches!(c.array_proto.own_slot(self.mc, Key::Str("constructor")).map(|p| p.slot), Some(Slot::Data(f)) if f.as_object().is_some_and(|f| ScopeLocal::ptr_eq(f, array)))
            && matches!(array.own_slot(self.mc, Key::Sym(c.symbols.species)).map(|p| p.slot), Some(Slot::Accessor { get: Some(f), .. }) if ScopeLocal::ptr_eq(f, species))
    }

    /// The element `index` of an array that is [iterated plainly](Self::iterates_plainly), or `None` at its end.
    pub fn array_values_step(&mut self, array: Value<'scope>, index: usize) -> Result<Option<Value<'scope>>, Error> {
        if let Some(o) = array.as_object() {
            #[expect(clippy::cast_precision_loss, reason = "the length is far below 2^53")]
            let there = if o.is_array() { o.elements().get(index) } else { Self::typed_number(o, index as f64).map(Value::Number) };
            if there.is_some() {
                return Ok(there);
            }
        }
        if index < self.iterated_length(array)? { self.iterated_element(array, index).map(Some) } else { Ok(None) }
    }

    /// Whether the iterators of arrays have no `return`.
    pub fn none_returns(&self) -> bool {
        let first = self.context.array_iterator_proto;
        let none = || core::iter::successors(Some(first), |p| p.proto()).all(|p| p.has_ordinary_properties() && p.own_slot(self.mc, Key::Str("return")).is_none());
        self.context.known_shapes.none_returns(self.mc, first, none)
    }

    /// The prototype of arrays, if nothing would show that a new array is taken apart without an iterator.
    pub fn arrays_are_plain(&self) -> Option<JsObject<'scope>> {
        let proto = self.context.array_proto;
        (self.walks_arrays() && self.none_returns()).then_some(proto)
    }

    /// The prototype of arrays, if nothing would show that the loop over a new one goes without an iterator, until it is left early. `walk` knows from
    /// now on that it is so.
    pub fn walks_parts(&self, walk: &crate::Walk) -> Option<JsObject<'scope>> {
        let proto = self.context.array_proto;
        self.walks_arrays().then(|| {
            walk.keep(proto, self.context.array_iterator_proto);
            proto
        })
    }

    /// Puts the first elements of `of` into `to`, and undefined where it has none. False if something could show that no iterator did it.
    pub fn take_elements(&self, of: Value<'scope>, to: &mut [Value<'scope>]) -> bool {
        let Some(o) = of.as_object().filter(|o| o.is_array() && o.sparse_length() == 0) else { return false };
        if !self.iterates_plainly(of) || !self.none_returns() {
            return false;
        }
        let elements = o.elements();
        for (i, to) in to.iter_mut().enumerate() {
            *to = elements.get(i).unwrap_or_default();
        }
        true
    }

    /// Adds to `list`, an array that a literal makes, the elements that the iterator of `of` would give, if that is not needed. Gives the index after
    /// the last one, or undefined.
    pub fn append_elements(&self, list: Value<'scope>, index: Value<'scope>, of: Value<'scope>) -> Value<'scope> {
        let (Some(list), Some(index)) = (list.as_object(), index.as_number()) else { return Value::Undefined };
        #[expect(clippy::cast_precision_loss, reason = "the length is far below 2^53")]
        let whole = |list: JsObject<'scope>| list.sparse_length() == 0 && list.elements().len() as f64 == index;
        if !whole(list) {
            return Value::Undefined;
        }
        let Some(more) = self.plain_list(of) else { return Value::Undefined };
        #[expect(clippy::cast_precision_loss, reason = "the length is far below 2^53")]
        let next = index + more.len() as f64;
        for v in more {
            list.elements().push(self.mc, v);
        }
        Value::Number(next)
    }

    /// The `return` method that the iterator of such an array has, and, if there is one, the iterator, which goes on at `index`.
    pub fn array_values_return(&mut self, array: Value<'scope>, index: usize) -> Result<(Option<Value<'scope>>, Value<'scope>), Error> {
        if self.none_returns() {
            return Ok((None, Value::Undefined));
        }
        let iterator = self.builtin_iterator(IteratorState::Array { target: Some(array), index, kind: IterKind::Values }).into();
        Ok((Some(iterator), self.get_named(iterator, "return")?))
    }

    pub fn string_iter_step(&mut self, o: JsObject<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let ObjectKind::Iterator(IteratorState::String { s, pos }) = o.borrow().kind else {
            return Err(self.throw(ErrorKind::Type, "next method called on an incompatible receiver"));
        };
        if let Some(w) = s.wide().filter(|_| s.lone_surrogates()) {
            let Some(&first) = w.get(pos) else { return Ok(None) };
            let pair = (0xD800..0xDC00).contains(&first) && w.get(pos + 1).is_some_and(|u| (0xDC00..0xE000).contains(u));
            let n = if pair { 2 } else { 1 };
            if let ObjectKind::Iterator(IteratorState::String { pos, .. }) = &mut o.borrow_mut(self.mc).kind {
                *pos += n;
            }
            return Ok(Some(self.string_units(&w[pos..pos + n]).into()));
        }
        let Some(c) = s[pos..].chars().next() else { return Ok(None) };
        if let ObjectKind::Iterator(IteratorState::String { pos, .. }) = &mut o.borrow_mut(self.mc).kind {
            *pos += c.len_utf8();
        }
        Ok(Some(if c.is_ascii() { self.unit_string(u16::from(c as u8)) } else { self.string(c.encode_utf8(&mut [0; 4])) }.into()))
    }

    /// The next step of `iterator` if `next` is one of the engine's own methods: these need no result object.
    #[inline]
    pub fn builtin_step(&mut self, iterator: Value<'scope>, next: Value<'scope>) -> Option<Result<Option<Value<'scope>>, Error>> {
        let (n, o) = (next.as_object()?, iterator.as_object()?);
        let known = self.context.builtin_nexts.get().iter().flatten().find(|b| ScopeLocal::ptr_eq(b.next, n))?.step;
        Some(known(self, o))
    }

    /// The next entry, or that there is none, if the iterator is a built-in one of entries and nothing would show that they are no arrays.
    pub fn step_entry(&mut self, iterator: Value<'scope>, next: Value<'scope>) -> Result<Option<Option<[Value<'scope>; 2]>>, Error> {
        let Some((n, o)) = next.as_object().zip(iterator.as_object()) else { return Ok(None) };
        if !matches!(o.borrow().kind, ObjectKind::CollectionIterator { kind: IterKind::Entries, .. }) {
            return Ok(None);
        }
        let known = self.context.builtin_nexts.get().iter().flatten().find(|b| ScopeLocal::ptr_eq(b.next, n)).and_then(|b| b.entry);
        match known.filter(|_| self.arrays_are_plain().is_some()) {
            Some(entry) => entry(self, o).map(Some),
            None => Ok(None),
        }
    }

    pub fn iterator_step(&mut self, it: IterRecord<'scope>) -> Result<Option<Value<'scope>>, Error> {
        if let Some(step) = self.builtin_step(it.iterator, it.next) {
            return step;
        }
        let r = self.call(it.next, it.iterator, &[])?;
        if r.as_object().is_none() {
            let what = self.to_string(r)?;
            return Err(self.throw(ErrorKind::Type, &format!("Iterator result {} is not an object", &**what)));
        }
        let done = self.get_named(r, "done")?;
        if self.to_boolean(done) { Ok(None) } else { Ok(Some(self.get_named(r, "value")?)) }
    }

    pub fn iterator_close(&mut self, iterator: Value<'scope>) -> Result<(), Error> {
        let ret = self.get_named(iterator, "return")?;
        if ret.is_nullish() {
            return Ok(());
        }
        let r = self.call(ret, iterator, &[])?;
        if r.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "Iterator result is not an object"));
        }
        Ok(())
    }

    pub fn iterator_close_abrupt(&mut self, iterator: Value<'scope>, e: Error) -> Error {
        if matches!(e, Error::Terminated) {
            return e;
        }
        let saved = self.mc.take_exception();
        let _ = self.iterator_close(iterator);
        self.mc.take_exception();
        if let Some(v) = saved {
            self.mc.raise(v);
        }
        e
    }

    pub fn iter_result(&self, value: Value<'scope>, done: bool) -> JsObject<'scope> {
        if let Some(shape) = self.context.result_shape.get() {
            let o = self.object_with(2);
            o.fill(self.mc, shape, [Slot::Data(value), Slot::Data(done.into())]);
            return o;
        }
        let o = self.object();
        o.set(self.mc, "value", value);
        o.set(self.mc, "done", done.into());
        self.context.result_shape.set(o.props().shape_handle());
        o
    }

    pub fn builtin_iterator(&self, state: IteratorState<'scope>) -> JsObject<'scope> {
        let proto = match state {
            IteratorState::Array { .. } => self.context.array_iterator_proto,
            IteratorState::String { .. } => self.context.string_iterator_proto,
        };
        ObjectData { kind: ObjectKind::Iterator(state), proto: Some(proto), ..ObjectData::default() }.alloc(self.mc)
    }

    pub fn array_iterator(&self, target: Value<'scope>, kind: IterKind) -> JsObject<'scope> {
        self.builtin_iterator(IteratorState::Array { target: Some(target), index: 0, kind })
    }

    /// The elements of `v`, if it is an array or typed array that is [iterated plainly](Self::iterates_plainly) and has them next to one another.
    pub fn plain_list(&self, v: Value<'scope>) -> Option<Vec<Value<'scope>>> {
        let o = v.as_object().filter(|_| self.iterates_plainly(v))?;
        if o.is_array() {
            return (o.sparse_length() == 0).then(|| o.elements().to_vec());
        }
        let (kind, view) = Self::typed_array(o)?;
        let mut numbers = Vec::new();
        Self::typed_load_numbers(kind, &view, 0, Self::view_length(&view, kind.size())?, &mut numbers).then(|| numbers.into_iter().map(Value::Number).collect())
    }

    pub fn to_list(&mut self, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        if let Some(list) = self.plain_list(v) {
            return Ok(list);
        }
        let it = self.get_iterator(v)?;
        let mut out = Vec::new();
        while let Some(x) = self.iterator_step(it)? {
            out.push(x);
        }
        Ok(out)
    }

    /// Whether the prototypes of `o` may have enumerable properties. `o` and they may be asked for their prototypes only when that runs no code.
    fn inherits_enumerable(&mut self, o: JsObject<'scope>) -> Result<bool, Error> {
        if !o.has_ordinary_properties() {
            return Ok(true);
        }
        let mut cur = self.get_prototype_of(o)?;
        let mut steps = 0;
        while let Some(p) = cur {
            self.count_prototype(&mut steps)?;
            if self.context.known_shapes.is_quiet(self.mc, p) {
                return Ok(false);
            }
            if !(p.has_ordinary_properties() || p.is_array() && p.elements().len() == 0) || p.props().any_enumerable() {
                return Ok(true);
            }
            cur = self.get_prototype_of(p)?;
            if cur.is_none() && p.has_ordinary_properties() {
                self.context.known_shapes.keep_quiet(self.mc, p);
            }
        }
        Ok(false)
    }

    /// The array of the names of an object's own enumerable properties, if it is one that [`Scope::own_enumerable_names`] knows them of. Others with
    /// the same names may get the same array: no script may.
    pub fn own_enumerable_array(&self, o: JsObject<'scope>) -> Option<JsObject<'scope>> {
        if !o.has_ordinary_properties() {
            return None;
        }
        let shape = o.props().shape_id();
        if let Some(names) = shape.and_then(|shape| self.context.known_shapes.names(self.mc, shape)) {
            return Some(names);
        }
        let names = self.array(self.own_enumerable_names(o)?.into_iter().map(Value::String).collect());
        if let Some(shape) = shape {
            self.context.known_shapes.keep_names(self.mc, shape, names);
        }
        Some(names)
    }

    /// The array of all names of an object's own properties, but symbols, if it is one of a shape for which that says it all. No script may get it.
    pub fn own_names_array(&mut self, o: JsObject<'scope>) -> Result<Option<JsObject<'scope>>, Error> {
        let Some(shape) = o.has_ordinary_properties().then(|| o.props().shape_id()).flatten() else { return Ok(None) };
        // Shapes are at even addresses.
        let shape = shape | 1;
        if let Some(names) = self.context.known_shapes.names(self.mc, shape) {
            return Ok(Some(names));
        }
        let names = self.own_property_keys(o)?.into_iter().filter(|k| matches!(k, PropertyKey::String(_))).map(Value::from).collect();
        let names = self.array(names);
        self.context.known_shapes.keep_names(self.mc, shape, names);
        Ok(Some(names))
    }

    /// Whether a property that a `for`-`in` loop over `v` found still is there.
    #[inline]
    pub fn for_in_still(&mut self, v: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if let (Some(o), ValueKind::String(name)) = (v.as_object(), key.kind())
            && o.has_ordinary_properties()
            && o.position(&name).is_some()
        {
            return Ok(true);
        }
        self.has_keyed(v, key)
    }

    /// The names that a `for`-`in` loop over `v` goes through, in an array that no script may get.
    pub fn for_in_keys(&mut self, v: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        if let Some(o) = v.as_object()
            && !self.inherits_enumerable(o)?
            && let Some(names) = self.own_enumerable_array(o)
        {
            return Ok(names);
        }
        let keys = self.for_in_list(v)?;
        Ok(self.array(keys))
    }

    fn for_in_list(&mut self, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        let mut seen: Vec<JsString<'scope>> = Vec::new();
        let mut out = Vec::new();
        if v.is_nullish() {
            return Ok(out);
        }
        let o = self.to_object(v)?;
        let mut cur = Some(o);
        let mut steps = 0;
        while let Some(o) = cur {
            self.count_prototype(&mut steps)?;
            // The keys of one object differ from one another
            let nearer = seen.len();
            for k in self.own_property_keys(o)? {
                let PropertyKey::String(s) = k else { continue };
                if seen[..nearer].iter().any(|x| **x == *s) {
                    continue;
                }
                seen.push(s);
                if self.get_own_property(o, Key::Str(&s))?.is_some_and(|p| p.enumerable) {
                    out.push(Value::String(s));
                }
            }
            cur = self.get_prototype_of(o)?;
        }
        Ok(out)
    }
}
