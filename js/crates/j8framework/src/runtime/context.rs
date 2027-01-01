use core::fmt;

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::GcSlot as Slot;
use crate::{Collect, Cow, GcCell, GcQueue, Mutation, ScopeLocal};

use crate::{ErrorKind, Job, JsObject, JsString, JsSymbol, Native, NativeFn, ObjectData, ObjectKind, Property, Reads, SymbolData, Value};

/// The `next` method of a kind of built-in iterator, and what it does before it makes a result object.
#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct BuiltinNext<'scope> {
    pub next: JsObject<'scope>,
    #[collect(require_static)]
    pub step: StepFn,
    /// What it does for an iterator of entries, but for the arrays that they are.
    #[collect(require_static)]
    pub entry: Option<EntryFn>,
}

pub type StepFn = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, JsObject<'scope>) -> Result<Option<Value<'scope>>, crate::Error>;

pub type EntryFn = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, JsObject<'scope>) -> Result<Option<[Value<'scope>; 2]>, crate::Error>;

#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct WellKnown<'scope> {
    pub iterator: JsSymbol<'scope>,
    pub async_iterator: JsSymbol<'scope>,
    pub has_instance: JsSymbol<'scope>,
    pub to_primitive: JsSymbol<'scope>,
    pub to_string_tag: JsSymbol<'scope>,
    pub species: JsSymbol<'scope>,
    pub unscopables: JsSymbol<'scope>,
    pub is_concat_spreadable: JsSymbol<'scope>,
    pub match_: JsSymbol<'scope>,
    pub match_all: JsSymbol<'scope>,
    pub replace: JsSymbol<'scope>,
    pub search: JsSymbol<'scope>,
    pub split: JsSymbol<'scope>,
    pub dispose: JsSymbol<'scope>,
    pub async_dispose: JsSymbol<'scope>,
}

impl<'scope> WellKnown<'scope> {
    pub fn all(&self) -> [(&'static str, JsSymbol<'scope>); 15] {
        [
            ("iterator", self.iterator),
            ("asyncIterator", self.async_iterator),
            ("hasInstance", self.has_instance),
            ("toPrimitive", self.to_primitive),
            ("toStringTag", self.to_string_tag),
            ("species", self.species),
            ("unscopables", self.unscopables),
            ("isConcatSpreadable", self.is_concat_spreadable),
            ("match", self.match_),
            ("matchAll", self.match_all),
            ("replace", self.replace),
            ("search", self.search),
            ("split", self.split),
            ("dispose", self.dispose),
            ("asyncDispose", self.async_dispose),
        ]
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct Context<'scope> {
    pub global: JsObject<'scope>,
    pub object_proto: JsObject<'scope>,
    pub function_proto: JsObject<'scope>,
    pub array_proto: JsObject<'scope>,
    pub string_proto: JsObject<'scope>,
    pub chars: alloc::vec::Vec<crate::JsString<'scope>>,
    /// What `typeof` gives, as in `Scope::TYPE_NAMES`: constants with the same text are the same string.
    pub type_names: alloc::vec::Vec<crate::JsString<'scope>>,
    pub empty: crate::JsString<'scope>,
    /// Sanderling: pre-allocated primitive string singletons (`"null"`, `"true"`, `"false"`),
    /// paired with `type_names[0]` (`"undefined"`) so `to_string` and `primitive_text` skip
    /// hashing and probing `KnownShapes::texts`.
    pub(crate) null_str: crate::JsString<'scope>,
    pub(crate) true_str: crate::JsString<'scope>,
    pub(crate) false_str: crate::JsString<'scope>,
    /// Sanderling: pre-allocated GC handles for `empty`, `chars`, and `TYPE_NAMES` so `constant_string`
    /// shares a single handle entry across all functions instead of claiming a new handle per constant slot.
    pub(crate) empty_handle: crate::Handle<'scope, crate::JsStr<'scope>>,
    pub(crate) char_handles: alloc::vec::Vec<crate::Handle<'scope, crate::JsStr<'scope>>>,
    pub(crate) type_name_handles: alloc::vec::Vec<crate::Handle<'scope, crate::JsStr<'scope>>>,
    pub number_proto: JsObject<'scope>,
    pub boolean_proto: JsObject<'scope>,
    pub error_protos: [JsObject<'scope>; ErrorKind::ALL.len()],
    pub symbol_proto: JsObject<'scope>,
    pub iterator_proto: JsObject<'scope>,
    pub array_iterator_proto: JsObject<'scope>,
    pub string_iterator_proto: JsObject<'scope>,
    pub generator_proto: JsObject<'scope>,
    pub generator_function_proto: JsObject<'scope>,
    pub async_function_proto: JsObject<'scope>,
    pub async_generator_function_proto: JsObject<'scope>,
    pub async_iterator_proto: JsObject<'scope>,
    pub async_generator_proto: JsObject<'scope>,
    pub async_from_sync_iterator_proto: JsObject<'scope>,
    pub promise_proto: JsObject<'scope>,
    pub promise_ctor: JsObject<'scope>,
    pub error_ctor: JsObject<'scope>,
    pub regexp_proto: JsObject<'scope>,
    pub regexp_ctor: JsObject<'scope>,
    pub eval: JsObject<'scope>,
    pub bigint_proto: JsObject<'scope>,
    pub map_proto: JsObject<'scope>,
    pub set_proto: JsObject<'scope>,
    pub weakmap_proto: JsObject<'scope>,
    pub weakset_proto: JsObject<'scope>,
    pub collection_iterator_proto: JsObject<'scope>,
    pub set_iterator_proto: JsObject<'scope>,
    pub iterator_helper_proto: JsObject<'scope>,
    pub wrap_iterator_proto: JsObject<'scope>,
    pub date_proto: JsObject<'scope>,
    pub weak_ref_proto: JsObject<'scope>,
    pub finalization_registry_proto: JsObject<'scope>,
    pub disposable_stack_proto: JsObject<'scope>,
    pub async_disposable_stack_proto: JsObject<'scope>,
    pub shadow_realm_proto: JsObject<'scope>,
    pub temporal: JsObject<'scope>,
    /// The prototypes of the classes of `Temporal`, in the order of their names.
    pub temporal_protos: [JsObject<'scope>; 8],
    /// The prototypes of the constructors of `Intl`, in the order in which they are made.
    pub intl_protos: [JsObject<'scope>; 10],
    /// Where the object that `Intl.NumberFormat` or `Intl.DateTimeFormat` was called on, without `new`, keeps the formatter.
    pub intl_symbol: JsSymbol<'scope>,
    pub regexp_string_iterator_proto: JsObject<'scope>,
    pub array_buffer_proto: JsObject<'scope>,
    pub shared_array_buffer_proto: JsObject<'scope>,
    pub data_view_proto: JsObject<'scope>,
    pub typed_array_ctor: JsObject<'scope>,
    pub typed_array_proto: JsObject<'scope>,
    pub typed_ctors: [JsObject<'scope>; 12],
    pub typed_protos: [JsObject<'scope>; 12],
    pub script_scope: JsObject<'scope>,
    pub symbols: WellKnown<'scope>,
    pub(crate) modules: GcCell<'scope, alloc::vec::Vec<crate::ModuleRecord<'scope>>>,
    pub symbol_registry: ScopeLocal<'scope, Cow<'scope, alloc::vec::Vec<(JsString<'scope>, JsSymbol<'scope>)>>>,
    pub random_state: AtomicU64,
    /// One queue for all realms of the agent, as the next.
    pub jobs: ScopeLocal<'scope, GcQueue<'scope, Job<'scope>>>,
    pub rejections: ScopeLocal<'scope, GcQueue<'scope, JsObject<'scope>>>,
    pub weak: GcCell<'scope, crate::WeakState<'scope>>,
    pub templates: Cow<'scope, alloc::collections::BTreeMap<(u32, u32), JsObject<'scope>>>,
    pub script_contexts: Cow<'scope, Vec<crate::JsEnv<'scope>>>,
    pub regexp_cache: [Slot<'scope, RegExpCompiled<'scope>>; RegExpCompiled::BUCKETS],
    pub regexp_literals: [Slot<'scope, RegExpLiteralEntry<'scope>>; RegExpCompiled::BUCKETS],
    pub last_match: LastMatch<'scope>,
    pub regexp_pristine: Cow<'scope, Option<RegExpPristine<'scope>>>,
    pub regexp_literal: Cow<'scope, crate::Static<Option<RegExpLiteral>>>,
    pub fast_builtins: Cow<'scope, crate::Static<FastTable>>,
    /// `Array.prototype[Symbol.iterator]` as it was made.
    pub array_values: Cow<'scope, Option<JsObject<'scope>>>,
    /// `[Symbol.iterator]` of the prototypes of strings, maps and sets as it was made.
    pub walkers: Cow<'scope, [Option<JsObject<'scope>>; 3]>,
    /// An array of the functions of scripts that do what a [`crate::Twin`] stands for, once they are of use.
    pub twins: Cow<'scope, Option<JsObject<'scope>>>,
    /// The constructor `Array` and its getter `[Symbol.species]`.
    pub array_makers: Cow<'scope, Option<[JsObject<'scope>; 2]>>,
    /// `Date.prototype[Symbol.toPrimitive]` as it was made.
    pub date_primitive: Cow<'scope, Option<JsObject<'scope>>>,
    /// `JSON.parse` as it was made.
    pub json_parse: Cow<'scope, Option<JsObject<'scope>>>,
    /// `%AbstractModuleSource%`, once it was asked for.
    pub module_source_ctor: Cow<'scope, Option<JsObject<'scope>>>,
    /// The object behind `document.all` ([`Value::DocumentAll`]), once the embedder made it.
    pub document_all: Cow<'scope, Option<JsObject<'scope>>>,
    /// `TypedArray.prototype[Symbol.iterator]` as it was made, and the getter `TypedArray[Symbol.species]`.
    pub typed_makers: Cow<'scope, Option<[JsObject<'scope>; 2]>>,
    /// What `callee` asks for in the arguments of strict functions, from the first of them on.
    pub thrower: Cow<'scope, Option<JsObject<'scope>>>,
    /// What the functions of `WebAssembly` keep for this realm, if it has them.
    pub web_assembly: Cow<'scope, Option<JsObject<'scope>>>,
    pub known_shapes: KnownShapes,
    pub builtin_nexts: Cow<'scope, [Option<BuiltinNext<'scope>>; 6]>,
    /// The embedder's objects for this realm. No property, prototype or binding leads here from script.
    pub host: Cow<'scope, Option<JsObject<'scope>>>,
    /// What `this` is outside functions, if not the global object itself (a browser's window proxy).
    pub outer_global: Cow<'scope, Option<JsObject<'scope>>>,
    /// The shape of what `next` gives, `{ value, done }`, once there was one.
    pub(crate) result_shape: crate::HandleSlot<'scope, crate::Shape<'scope>>,
    /// Last small JSON record in this realm. The traced slot keeps only the
    /// immutable property layout, never a parsed object or its field values.
    pub json_shape: crate::HandleSlot<'scope, crate::Shape<'scope>>,
    /// The shape of the functions that [`Self::name_with`] made, once there was one.
    named_shape: crate::HandleSlot<'scope, crate::Shape<'scope>>,
    pub indexed_cache: AtomicU64,
    pub async_evaluation_order: AtomicU64,
    /// See [`Self::shares_memory`].
    own_memory: AtomicBool,
}

/// What was found out about prototypes by their shapes, which holds until the next collection.
#[derive(Collect)]
#[collect(require_static)]
pub struct KnownShapes {
    /// See [`Mutation::generation`].
    generation: AtomicU64,
    /// Of the prototypes of array iterators, if none of them has a `return`.
    endless: [AtomicUsize; Self::ITERATORS],
    /// Of a prototype without enumerable properties that inherits from none.
    quiet: AtomicUsize,
    /// Which array has the names of the enumerable properties of objects of a shape: both by address.
    names: [[AtomicUsize; 2]; Self::NAMES],
    /// Of the prototype of array iterators, and where that has `next`.
    next: [AtomicUsize; 2],
    /// Of the prototype of arrays, and where that has `constructor`.
    constructor: [AtomicUsize; 2],
    /// Of the objects with so many arguments, of sloppy and of strict functions.
    arguments: [[AtomicUsize; Self::ARGUMENTS]; 2],
    /// The bits of numbers and the addresses of their texts.
    numbers: [(AtomicU64, AtomicUsize); Self::NUMBERS],
    /// Sanderling: 4096-slot 2-way set-associative cache (2048 sets × 2 ways) of short ASCII texts
    /// by their bytes, preventing direct-mapped thrashing of hot property names.
    texts: [[AtomicUsize; 2]; Self::TEXT_SETS],
    /// Sanderling: 2-way set-associative cache of GC `Handle` IDs for short ASCII constant strings,
    /// avoiding duplicate handle allocations across functions in `constant_string` / `kept_name`.
    const_handles: [[AtomicUsize; 2]; Self::CONST_HANDLES],
}

impl Default for KnownShapes {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(0),
            endless: Default::default(),
            quiet: AtomicUsize::new(0),
            next: Default::default(),
            constructor: Default::default(),
            arguments: Default::default(),
            names: [const { [const { AtomicUsize::new(0) }; 2] }; Self::NAMES],
            numbers: [const { (AtomicU64::new(0), AtomicUsize::new(0)) }; Self::NUMBERS],
            texts: [const { [const { AtomicUsize::new(0) }; 2] }; Self::TEXT_SETS],
            const_handles: [const { [const { AtomicUsize::new(0) }; 2] }; Self::CONST_HANDLES],
        }
    }
}

impl KnownShapes {
    const ITERATORS: usize = 3;
    /// In place of the shape of an object without one.
    const NONE: usize = 1;
    const NAMES: usize = 1024;
    const ARGUMENTS: usize = 8;
    const NUMBERS: usize = 256;
    const TEXT_SETS: usize = 2048;
    const CONST_HANDLES: usize = 512;

    /// Forgets all if there was a collection since.
    #[inline]
    fn renew(&self, mc: &Mutation<'_>) {
        if self.generation.load(Ordering::Relaxed) != mc.generation() {
            self.renew_slow(mc);
        }
    }

    #[cold]
    #[inline(never)]
    fn renew_slow(&self, mc: &Mutation<'_>) {
        self.generation.store(mc.generation(), Ordering::Relaxed);
        self.endless
            .iter()
            .chain(self.texts.iter().flatten())
            .chain(self.const_handles.iter().flatten())
            .chain([&self.quiet, &self.next[0], &self.constructor[0]])
            .chain(self.arguments.iter().flatten())
            .chain(self.names.iter().map(|[shape, _]| shape))
            .for_each(|shape| shape.store(0, Ordering::Relaxed));
        self.numbers.iter().for_each(|(_, text)| text.store(0, Ordering::Relaxed));
    }

    /// Whether the prototypes `first` and up have the shapes for which `holds` was true the last time; else asks it, and keeps them if it is.
    pub(crate) fn none_returns<'scope>(&self, mc: &Mutation<'scope>, first: JsObject<'scope>, holds: impl FnOnce() -> bool) -> bool {
        self.renew(mc);
        let shapes = || core::iter::successors(Some(first), |p| p.proto()).map(|p| if p.has_ordinary_properties() { p.props().shape_id().unwrap_or(Self::NONE) } else { Self::NONE });
        if shapes().chain([0]).zip(self.endless.iter().map(|shape| shape.load(Ordering::Relaxed)).chain([0])).all(|(now, known)| now == known) && self.endless[0].load(Ordering::Relaxed) != 0 {
            return true;
        }
        let holds = holds();
        if holds && shapes().count() == Self::ITERATORS && shapes().all(|shape| shape != Self::NONE) {
            self.endless.iter().zip(shapes()).for_each(|(to, shape)| to.store(shape, Ordering::Relaxed));
        }
        holds
    }

    /// The `next` of `o`, the prototype of array iterators, if that is no accessor.
    #[inline]
    pub(crate) fn next<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) -> Option<Value<'scope>> {
        self.renew(mc);
        Self::kept(&self.next, "next", o)
    }

    /// The `constructor` of `o`, the prototype of arrays, if that is no accessor.
    #[inline]
    pub(crate) fn constructor<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) -> Option<Value<'scope>> {
        self.renew(mc);
        Self::kept(&self.constructor, "constructor", o)
    }

    /// What `o` has as `name`, where objects of the shape that `kept` has have it.
    #[inline]
    fn kept<'scope>([known, slot]: &[AtomicUsize; 2], name: &str, o: JsObject<'scope>) -> Option<Value<'scope>> {
        let shape = o.props().shape_id()?;
        if shape != known.load(Ordering::Relaxed) {
            slot.store(o.props().position(name)?, Ordering::Relaxed);
            known.store(shape, Ordering::Relaxed);
        }
        o.props().read_data(slot.load(Ordering::Relaxed))
    }

    /// Whether `o` is a prototype that [`Self::keep_quiet`] was told of.
    pub(crate) fn is_quiet<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) -> bool {
        self.renew(mc);
        o.proto().is_none() && o.has_ordinary_properties() && o.props().shape_id().is_some_and(|shape| shape == self.quiet.load(Ordering::Relaxed))
    }

    /// `o` is ordinary, inherits nothing, and has no enumerable property.
    pub(crate) fn keep_quiet<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>) {
        self.renew(mc);
        self.quiet.store(o.props().shape_id().unwrap_or(0), Ordering::Relaxed);
    }

    /// The shape kept for the object with `count` arguments.
    pub(crate) fn arguments<'scope>(&self, mc: &Mutation<'scope>, strict: bool, count: usize) -> Option<crate::ShapeRef<'scope>> {
        self.renew(mc);
        let shape = self.arguments[usize::from(strict)].get(count)?.load(Ordering::Relaxed);
        // SAFETY: the shape was there after the last collection, so it still is.
        (shape != 0).then(|| unsafe { crate::ShapeKey::from_id(shape).handle() })
    }

    pub(crate) fn keep_arguments<'scope>(&self, mc: &Mutation<'scope>, strict: bool, count: usize, o: JsObject<'scope>) {
        self.renew(mc);
        if let Some(to) = self.arguments[usize::from(strict)].get(count) {
            to.store(o.props().shape_id().unwrap_or(0), Ordering::Relaxed);
        }
    }

    /// The string that `make` gave for `x`, or gives now.
    #[inline]
    pub(crate) fn number<'scope>(&self, mc: &Mutation<'scope>, x: f64, make: impl FnOnce() -> crate::JsString<'scope>) -> crate::JsString<'scope> {
        self.renew(mc);
        let bits = x.to_bits();
        let (known, text) = &self.numbers[(bits.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize % Self::NUMBERS];
        let at = text.load(Ordering::Relaxed);
        if at != 0 && known.load(Ordering::Relaxed) == bits {
            // SAFETY: as in `names`.
            return unsafe { crate::gc_from_raw(core::ptr::with_exposed_provenance(at)) };
        }
        let made = make();
        // To make it may have taken a collection.
        self.renew(mc);
        known.store(bits, Ordering::Relaxed);
        text.store(made.as_ptr().expose_provenance(), Ordering::Relaxed);
        made
    }

    #[inline]
    fn text_hash(text: &str) -> u64 {
        const K: u64 = 0x9E37_79B9_7F4A_7C15;
        let b = text.as_bytes();
        let len = b.len();
        // Sanderling: fast u16/u32/u64 path for short keys (`<= 8` bytes, the common case for
        // JS property names) instead of a byte-by-byte fold, followed by a 32-bit avalanche mix
        // so both the set index (bits 53..64) and tag (bits 37..53) depend on every byte.
        if len <= 8 {
            let word = match len {
                0 => 0,
                1 => u64::from(b[0]),
                2 => u64::from(u16::from_ne_bytes([b[0], b[1]])),
                3 => u64::from(u16::from_ne_bytes([b[0], b[1]])) | (u64::from(b[2]) << 16),
                4 => u64::from(u32::from_ne_bytes([b[0], b[1], b[2], b[3]])),
                5..=7 => {
                    let lo = u64::from(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
                    let hi = u64::from(u32::from_ne_bytes([b[len - 4], b[len - 3], b[len - 2], b[len - 1]]));
                    lo | (hi << 32)
                }
                8 => u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
                _ => unreachable!(),
            };
            let h = ((len as u64).rotate_left(5) ^ word).wrapping_mul(K);
            return (h ^ (h >> 32)).wrapping_mul(K);
        }
        let mix = |hash: u64, part: u64| (hash.rotate_left(5) ^ part).wrapping_mul(K);
        let mut parts = b.chunks_exact(8);
        let mut hash = len as u64;
        for part in parts.by_ref() {
            hash = mix(hash, u64::from_ne_bytes([part[0], part[1], part[2], part[3], part[4], part[5], part[6], part[7]]));
        }
        if !parts.remainder().is_empty() {
            let tail = &b[len - 8..len];
            hash = mix(hash, u64::from_ne_bytes([tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7]]));
        }
        (hash ^ (hash >> 32)).wrapping_mul(K)
    }

    /// The string with these ASCII characters, at most [`crate::JsStr::SHORT`] of them: the same one as the last time, so that what is known about names by
    /// their addresses is found for a text put together anew, too.
    #[inline]
    pub(crate) fn text<'scope>(&self, mc: &Mutation<'scope>, text: &str) -> crate::JsString<'scope> {
        debug_assert!(text.is_ascii() && text.len() <= crate::JsStr::SHORT, "a short ASCII text");
        self.renew(mc);
        let hash = Self::text_hash(text);
        let [slot0, slot1] = &self.texts[((hash >> 53) as usize) & (Self::TEXT_SETS - 1)];
        #[cfg(target_pointer_width = "64")]
        {
            // Sanderling: pack a non-zero 16-bit hash fingerprint into the unused top 16 bits of
            // each 64-bit user-mode pointer so empty slots and hash collisions reject in a single
            // register compare without chasing cold GC-heap `JsStr` cache lines.
            const PTR_MASK: usize = (1usize << 48) - 1;
            const TAG_MASK: usize = !PTR_MASK;
            let tag = ((((hash >> 37) as usize) & 0xFFFF) | 1) << 48;
            let at0 = slot0.load(Ordering::Relaxed);
            if at0 & TAG_MASK == tag {
                // SAFETY: `tag` has bit 48 set so `at0 != 0`; low 48 bits hold a live `JsStr` ptr from this generation.
                let known: crate::JsString<'scope> = unsafe { crate::gc_from_raw(core::ptr::with_exposed_provenance(at0 & PTR_MASK)) };
                if known.as_bytes() == text.as_bytes() {
                    return known;
                }
            }
            let at1 = slot1.load(Ordering::Relaxed);
            if at1 & TAG_MASK == tag {
                // SAFETY: as above.
                let known: crate::JsString<'scope> = unsafe { crate::gc_from_raw(core::ptr::with_exposed_provenance(at1 & PTR_MASK)) };
                if known.as_bytes() == text.as_bytes() {
                    // Sanderling: promote way-1 hit to MRU way 0 so hot keys survive collisions.
                    slot1.store(at0, Ordering::Relaxed);
                    slot0.store(at1, Ordering::Relaxed);
                    return known;
                }
            }
            let made = crate::JsStr::alloc_known(mc, text, true);
            // To make it may have taken a collection.
            self.renew(mc);
            let ptr = made.as_ptr().expose_provenance();
            if ptr & TAG_MASK == 0 {
                let prev0 = slot0.load(Ordering::Relaxed);
                slot1.store(prev0, Ordering::Relaxed);
                slot0.store(tag | ptr, Ordering::Relaxed);
            }
            made
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            let at0 = slot0.load(Ordering::Relaxed);
            if at0 != 0 {
                // SAFETY: as in `names`.
                let known: crate::JsString<'scope> = unsafe { crate::gc_from_raw(core::ptr::with_exposed_provenance(at0)) };
                if known.as_bytes() == text.as_bytes() {
                    return known;
                }
            }
            let at1 = slot1.load(Ordering::Relaxed);
            if at1 != 0 {
                // SAFETY: as in `names`.
                let known: crate::JsString<'scope> = unsafe { crate::gc_from_raw(core::ptr::with_exposed_provenance(at1)) };
                if known.as_bytes() == text.as_bytes() {
                    slot1.store(at0, Ordering::Relaxed);
                    slot0.store(at1, Ordering::Relaxed);
                    return known;
                }
            }
            let made = crate::JsStr::alloc_known(mc, text, true);
            self.renew(mc);
            let prev0 = slot0.load(Ordering::Relaxed);
            slot1.store(prev0, Ordering::Relaxed);
            slot0.store(made.as_ptr().expose_provenance(), Ordering::Relaxed);
            made
        }
    }

    /// Sanderling: 2-way set-associative handle cache for short ASCII constant strings so multiple
    /// functions share a single GC `Handle` entry and `JsStr` instead of claiming duplicate handles.
    #[inline]
    pub(crate) fn const_handle<'scope>(&self, mc: &Mutation<'scope>, text: &str) -> (crate::Handle<'scope, crate::JsStr<'scope>>, crate::JsString<'scope>) {
        debug_assert!(text.is_ascii() && text.len() <= crate::JsStr::SHORT, "a short ASCII text");
        self.renew(mc);
        let hash = Self::text_hash(text);
        let [slot0, slot1] = &self.const_handles[((hash >> 55) as usize) & (Self::CONST_HANDLES - 1)];
        let id0 = slot0.load(Ordering::Relaxed);
        if id0 != 0 {
            // SAFETY: handle id was recorded after the last collection (`renew` clears on collection).
            let h: crate::Handle<'scope, crate::JsStr<'scope>> = unsafe { crate::Handle::from_id(id0) };
            let known = h.get();
            if known.as_bytes() == text.as_bytes() {
                return (h, known);
            }
        }
        let id1 = slot1.load(Ordering::Relaxed);
        if id1 != 0 {
            // SAFETY: as above.
            let h: crate::Handle<'scope, crate::JsStr<'scope>> = unsafe { crate::Handle::from_id(id1) };
            let known = h.get();
            if known.as_bytes() == text.as_bytes() {
                slot1.store(id0, Ordering::Relaxed);
                slot0.store(id1, Ordering::Relaxed);
                return (h, known);
            }
        }
        let s = self.text(mc, text);
        let h = mc.gc_scope().handle_to(s);
        self.renew(mc);
        let prev0 = slot0.load(Ordering::Relaxed);
        slot1.store(prev0, Ordering::Relaxed);
        slot0.store(h.id(), Ordering::Relaxed);
        (h, s)
    }

    fn place(&self, shape: usize) -> &[AtomicUsize; 2] {
        &self.names[(shape >> 3 ^ shape >> 9) % Self::NAMES]
    }

    /// The array kept for `shape`.
    pub(crate) fn names<'scope>(&self, mc: &Mutation<'scope>, shape: usize) -> Option<JsObject<'scope>> {
        self.renew(mc);
        let [known, names] = self.place(shape);
        // SAFETY: the array was there after the last collection, so it still is, and at the same place.
        (known.load(Ordering::Relaxed) == shape).then(|| unsafe { crate::gc_from_raw(core::ptr::with_exposed_provenance(names.load(Ordering::Relaxed))) })
    }

    pub(crate) fn keep_names<'scope>(&self, mc: &Mutation<'scope>, shape: usize, names: JsObject<'scope>) {
        self.renew(mc);
        let [known, to] = self.place(shape);
        known.store(shape, Ordering::Relaxed);
        to.store(names.as_ptr().expose_provenance(), Ordering::Relaxed);
    }
}

/// What `RegExp.$1` and its kin tell about. Hardly any page asks, so a search keeps only what it takes to do it again.
#[derive(Default, Collect)]
#[collect(no_drop)]
pub struct LastMatch<'scope> {
    pub program: Slot<'scope, crate::Static<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>,
    pub text: Slot<'scope, crate::JsStr<'scope>>,
    /// What a script put in `RegExp.input`, if [`LastMatch::REPLACED`] is set.
    pub input: Slot<'scope, crate::JsStr<'scope>>,
    /// Where the search began, above two flags.
    pub from: AtomicU64,
}

impl<'scope> LastMatch<'scope> {
    /// The search took every match from its beginning on; the last of them counts.
    pub const EVERY: u64 = 1;
    /// `RegExp.input` was assigned since.
    pub const REPLACED: u64 = 2;

    #[inline]
    pub fn keep(&self, mc: &crate::Mutation<'scope>, program: ScopeLocal<'scope, crate::Static<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>, text: crate::JsString<'scope>, from: usize, every: bool) {
        self.program.set(mc.gc_scope(), Some(program));
        self.text.set(mc.gc_scope(), Some(text));
        self.from.store((from as u64) << 2 | u64::from(every), core::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct RegExpPristine<'scope> {
    pub shape: crate::ShapeRef<'scope>,
    pub last_index: crate::ShapeRef<'scope>,
    pub words: [(u16, Value<'scope>); 10],
    pub constructor: (u16, Value<'scope>),
    pub methods: [JsObject<'scope>; 5],
    pub species: JsObject<'scope>,
    /// Of the arrays with a match: they have an `index`, the `input` and the `groups`.
    pub found: crate::ShapeRef<'scope>,
}

pub type RegExpLiteral = for<'scope, 'a> fn(&crate::Scope<'scope, 'a>, &str, u16) -> Result<Value<'scope>, crate::Error>;

#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct RegExpLiteralEntry<'scope> {
    #[collect(require_static)]
    pub ptr: usize,
    #[collect(require_static)]
    pub len: usize,
    #[collect(require_static)]
    pub flags: u16,
    pub compiled: RegExpCompiled<'scope>,
    pub shared: crate::RegExpShared<'scope>,
}

pub type Fast0 = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, Value<'scope>) -> Option<Value<'scope>>;

pub type Fast1 = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, Value<'scope>, Value<'scope>) -> Option<Value<'scope>>;

pub type Fast2 = for<'scope, 'x> fn(&mut crate::Scope<'scope, 'x>, Value<'scope>, Value<'scope>, Value<'scope>) -> Option<Value<'scope>>;

#[derive(Clone, Copy)]
pub enum FastCall {
    A0(Fast0),
    A1(Fast1),
    A2(Fast2),
}

impl FastCall {
    pub fn arity(self) -> u8 {
        match self {
            Self::A0(_) => 0,
            Self::A1(_) => 1,
            Self::A2(_) => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastOut {
    Value,
    Number,
    Bool,
}

#[derive(Clone, Copy)]
pub struct FastBuiltin {
    pub native: NativeFn,
    pub call: FastCall,
    pub out: FastOut,
    pub inline_push: bool,
}

#[derive(Clone, Copy)]
pub struct FastTable {
    len: u8,
    entries: [Option<FastBuiltin>; Self::CAP],
}

impl Default for FastTable {
    fn default() -> Self {
        Self { len: 0, entries: [None; Self::CAP] }
    }
}

impl FastTable {
    pub(crate) const CAP: usize = 24;

    pub fn push(&mut self, entry: FastBuiltin) {
        let i = usize::from(self.len);
        assert!(i < Self::CAP, "fast builtin table is full");
        self.entries[i] = Some(entry);
        self.len += 1;
    }

    pub fn get(&self, index: usize) -> Option<FastBuiltin> {
        self.entries.get(index).copied().flatten()
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, FastBuiltin)> + '_ {
        let n = usize::from(self.len);
        self.entries[..n].iter().enumerate().filter_map(|(i, e)| e.map(|e| (u32::try_from(i).unwrap_or(0), e)))
    }
}

#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct RegExpCompiled<'scope> {
    pub source: JsString<'scope>,
    pub flags: JsString<'scope>,
    pub compiled: ScopeLocal<'scope, crate::Static<alloc::boxed::Box<dyn core::any::Any + Send + Sync>>>,
}

impl RegExpCompiled<'_> {
    pub const BUCKETS: usize = 256;
    const FNV: (u64, u64) = (0xcbf2_9ce4_8422_2325, 0x0100_0000_01b3);

    pub fn bucket(source: &str, flags: &str) -> usize {
        let h = source.bytes().chain([0]).chain(flags.bytes()).fold(Self::FNV.0, |h, b| (h ^ u64::from(b)).wrapping_mul(Self::FNV.1));
        usize::try_from(h % Self::BUCKETS as u64).unwrap_or(0)
    }
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Context")
    }
}

impl<'scope> Context<'scope> {
    /// Whether other threads can have the WebAssembly memories that this realm makes, if they are to be shared. If not, a memory is of its realm's thread
    /// alone and has an ordinary `ArrayBuffer`, which still runs programs that can do without threads.
    pub fn shares_memory(&self) -> bool {
        !self.own_memory.load(Ordering::Relaxed)
    }

    /// Has [`Self::shares_memory`] say no from now on.
    pub fn keep_memory(&self) {
        self.own_memory.store(true, Ordering::Relaxed);
    }

    /// Lets go of the regular expressions kept for the next time they are asked for. Those in use stay.
    pub fn forget_regexps(&self, mc: &crate::Mutation<'scope>) {
        self.regexp_cache.iter().for_each(|slot| slot.set(mc.gc_scope(), None));
        self.regexp_literals.iter().for_each(|slot| slot.set(mc.gc_scope(), None));
    }

    /// The realm's module table, read only: a lookup that runs no JS (`Scope::modules` holds the
    /// same guard while a scope is at hand)
    pub fn module_table(&self) -> crate::CellRef<'_, alloc::vec::Vec<crate::ModuleRecord<'scope>>> {
        self.modules.borrow()
    }

    fn new(mc: &Mutation<'scope>) -> Self {
        let object_proto = ObjectData::default().alloc(mc);
        let derived = |proto: JsObject<'scope>| ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(mc);
        let error = derived(object_proto);
        let error_protos = ErrorKind::ALL.map(|k| if k == ErrorKind::Error { error } else { derived(error) });
        let symbol = |d: &str| mc.alloc(SymbolData { description: Some(alloc::format!("Symbol.{d}").into()), private: false });
        let iterator_proto = derived(object_proto);
        let async_iterator_proto = derived(object_proto);
        let function_proto = derived(object_proto);
        let placeholder = |proto: JsObject<'scope>| ObjectData { kind: ObjectKind::Native(Native::function(Self::no_regexp)), proto: Some(proto), ..ObjectData::default() }.alloc(mc);
        let typed_array_ctor = placeholder(function_proto);
        let typed_array_proto = derived(object_proto);
        let array_proto = derived(object_proto);
        object_proto.get().watch();
        array_proto.get().watch();
        let chars: alloc::vec::Vec<_> = (0u8..128).map(|c| crate::JsStr::alloc_known(mc, alloc::string::String::from(char::from(c)).as_str(), true)).collect();
        let char_handles: alloc::vec::Vec<_> = chars.iter().map(|&s| mc.gc_scope().handle_to(s)).collect();
        let type_names: alloc::vec::Vec<_> = crate::Scope::TYPE_NAMES.iter().chain(&crate::Scope::OBJECT_TEXTS).map(|s| crate::JsStr::alloc_known(mc, s, true)).collect();
        let type_name_handles: alloc::vec::Vec<_> = type_names[..crate::Scope::TYPE_NAMES.len()].iter().map(|&s| mc.gc_scope().handle_to(s)).collect();
        let empty = crate::JsStr::alloc_known(mc, "", true);
        let empty_handle = mc.gc_scope().handle_to(empty);
        let null_str = crate::JsStr::alloc_known(mc, "null", true);
        let true_str = crate::JsStr::alloc_known(mc, "true", true);
        let false_str = crate::JsStr::alloc_known(mc, "false", true);
        Self {
            date_proto: derived(object_proto),
            weak_ref_proto: derived(object_proto),
            disposable_stack_proto: derived(object_proto),
            async_disposable_stack_proto: derived(object_proto),
            shadow_realm_proto: derived(object_proto),
            temporal: derived(object_proto),
            temporal_protos: core::array::from_fn(|_| derived(object_proto)),
            intl_protos: core::array::from_fn(|_| derived(object_proto)),
            intl_symbol: mc.alloc(SymbolData { description: Some("IntlLegacyConstructedSymbol".into()), private: false }),
            finalization_registry_proto: derived(object_proto),
            regexp_string_iterator_proto: derived(iterator_proto),
            array_buffer_proto: derived(object_proto),
            shared_array_buffer_proto: derived(object_proto),
            data_view_proto: derived(object_proto),
            typed_array_ctor,
            typed_array_proto,
            typed_ctors: [(); 12].map(|()| placeholder(typed_array_ctor)),
            typed_protos: [(); 12].map(|()| derived(typed_array_proto)),
            symbol_proto: derived(object_proto),
            iterator_proto,
            array_iterator_proto: derived(iterator_proto),
            string_iterator_proto: derived(iterator_proto),
            generator_proto: derived(iterator_proto),
            async_iterator_proto,
            generator_function_proto: derived(function_proto),
            async_function_proto: derived(function_proto),
            async_generator_function_proto: derived(function_proto),
            async_generator_proto: derived(async_iterator_proto),
            async_from_sync_iterator_proto: derived(async_iterator_proto),
            promise_proto: derived(object_proto),
            promise_ctor: placeholder(function_proto),
            error_ctor: placeholder(function_proto),
            regexp_proto: derived(object_proto),
            regexp_ctor: placeholder(function_proto),
            eval: ObjectData { kind: ObjectKind::Native(Native::function(Self::no_eval)), proto: Some(function_proto), ..ObjectData::default() }.alloc(mc),
            bigint_proto: derived(object_proto),
            map_proto: derived(object_proto),
            set_proto: derived(object_proto),
            weakmap_proto: derived(object_proto),
            weakset_proto: derived(object_proto),
            collection_iterator_proto: derived(iterator_proto),
            set_iterator_proto: derived(iterator_proto),
            iterator_helper_proto: derived(iterator_proto),
            wrap_iterator_proto: derived(iterator_proto),
            script_scope: Self::wide(ObjectData::default().alloc(mc)),
            symbols: WellKnown {
                iterator: symbol("iterator"),
                async_iterator: symbol("asyncIterator"),
                has_instance: symbol("hasInstance"),
                to_primitive: symbol("toPrimitive"),
                to_string_tag: symbol("toStringTag"),
                species: symbol("species"),
                unscopables: symbol("unscopables"),
                is_concat_spreadable: symbol("isConcatSpreadable"),
                match_: symbol("match"),
                match_all: symbol("matchAll"),
                replace: symbol("replace"),
                search: symbol("search"),
                split: symbol("split"),
                dispose: symbol("dispose"),
                async_dispose: symbol("asyncDispose"),
            },
            jobs: mc.alloc(GcQueue::new(mc)),
            rejections: mc.alloc(GcQueue::new(mc)),
            regexp_cache: core::array::from_fn(|_| Slot::default()),
            regexp_literals: core::array::from_fn(|_| Slot::default()),
            last_match: LastMatch::default(),
            regexp_pristine: Cow::new(mc, None),
            regexp_literal: Cow::new(mc, crate::Static(None)),
            fast_builtins: Cow::new(mc, crate::Static(FastTable::default())),
            array_values: Cow::new(mc, None),
            walkers: Cow::new(mc, [None; 3]),
            twins: Cow::new(mc, None),
            array_makers: Cow::new(mc, None),
            date_primitive: Cow::new(mc, None),
            json_parse: Cow::new(mc, None),
            module_source_ctor: Cow::new(mc, None),
            document_all: Cow::new(mc, None),
            typed_makers: Cow::new(mc, None),
            thrower: Cow::new(mc, None),
            web_assembly: Cow::new(mc, None),
            known_shapes: KnownShapes::default(),
            builtin_nexts: Cow::new(mc, [None; 6]),
            host: Cow::new(mc, None),
            outer_global: Cow::new(mc, None),
            result_shape: crate::HandleSlot::default(),
            json_shape: crate::HandleSlot::default(),
            named_shape: crate::HandleSlot::default(),
            indexed_cache: AtomicU64::new(0),
            async_evaluation_order: AtomicU64::new(0),
            own_memory: AtomicBool::new(false),
            symbol_registry: mc.alloc(Cow::new(mc, alloc::vec::Vec::new())),
            modules: GcCell::new(mc, alloc::vec::Vec::new()),
            weak: GcCell::new(mc, crate::WeakState::default()),
            random_state: AtomicU64::new(0),
            templates: Cow::new(mc, alloc::collections::BTreeMap::new()),
            script_contexts: Cow::new(mc, Vec::new()),
            global: Self::wide(derived(object_proto)),
            object_proto,
            function_proto,
            array_proto,
            string_proto: derived(object_proto),
            chars,
            type_names,
            empty,
            null_str,
            true_str,
            false_str,
            empty_handle,
            char_handles,
            type_name_handles,
            number_proto: derived(object_proto),
            boolean_proto: derived(object_proto),
            error_protos,
        }
    }

    fn wide(o: JsObject<'scope>) -> JsObject<'scope> {
        o.get().widen();
        o
    }

    fn no_regexp<'g>(a: &mut crate::Scope<'g, '_>, _: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, crate::Error> {
        Err(a.throw(ErrorKind::Syntax, "regular expressions are not available in this realm"))
    }

    fn no_eval<'g>(a: &mut crate::Scope<'g, '_>, _: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, crate::Error> {
        Err(a.throw(ErrorKind::Type, "eval is not available in this realm"))
    }

    /// `%ThrowTypeError%`, the getter and setter of what strict functions and their `arguments` don't tell. For functions that aren't strict,
    /// see `Invoke::told_of`.
    pub fn throw_type_error(&self, mc: &Mutation<'scope>) -> JsObject<'scope> {
        fn throws<'g>(a: &mut crate::Scope<'g, '_>, this: Value<'g>, _: &[Value<'g>]) -> Result<Value<'g>, crate::Error> {
            if let Some(told) = this.as_object().and_then(|function| a.invoke.told_of(a, function)) {
                return Ok(told);
            }
            Err(a.throw(ErrorKind::Type, "'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them"))
        }
        if let Some(thrower) = *self.thrower.get() {
            return thrower;
        }
        let thrower = self.native(mc, throws);
        let fixed = |v: Value<'scope>| Property { slot: crate::Slot::Data(v), enumerable: false, writable: false, configurable: false };
        thrower.define(mc, "length", fixed(0.0.into()));
        thrower.define(mc, "name", fixed(self.empty.into()));
        thrower.set_non_extensible(mc, true);
        self.thrower.set(mc, Some(thrower));
        thrower
    }

    pub fn error_proto(&self, kind: ErrorKind) -> JsObject<'scope> {
        self.error_protos[kind as usize]
    }

    pub fn native(&self, mc: &Mutation<'scope>, f: NativeFn) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::Native(Native::function(f)), proto: Some(self.function_proto), ..ObjectData::default() }.alloc(mc)
    }

    pub fn name_function(&self, mc: &Mutation<'scope>, f: JsObject<'scope>, name: &str, length: Option<u32>) {
        let name = if name.is_empty() { self.empty } else { crate::JsStr::alloc(mc, name) };
        match length {
            Some(n) => self.name_with(mc, f, name.into(), f64::from(n)),
            None => f.define(mc, "name", Self::told(name.into())),
        }
    }

    /// A property as functions have them: [`Self::name_function`].
    fn told(v: Value<'scope>) -> Property<'scope> {
        Property { slot: crate::Slot::Data(v), enumerable: false, writable: false, configurable: true }
    }

    /// Gives `f`, a new native function, its `length` and `name`.
    pub fn name_with(&self, mc: &Mutation<'scope>, f: JsObject<'scope>, name: Value<'scope>, length: f64) {
        // Those that inherit from the same start from the same shape.
        let usual = f.props().shape_id().is_none() && f.has_ordinary_properties() && f.props().is_empty() && f.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, self.function_proto));
        if let Some(shape) = self.named_shape.get().filter(|_| usual) {
            return f.fill(mc, shape, [crate::Slot::Data(length.into()), crate::Slot::Data(name)]);
        }
        f.define(mc, "length", Self::told(length.into()));
        f.define(mc, "name", Self::told(name));
        if usual {
            self.named_shape.set(f.props().shape_handle());
        }
    }

    pub fn named_native(&self, mc: &Mutation<'scope>, f: NativeFn, name: &str, length: u32) -> JsObject<'scope> {
        let func = self.native(mc, f);
        self.name_function(mc, func, name, Some(length));
        func
    }

    /// The getter of `name` that gives what `reads` says, as `f` does.
    pub fn reading_getter(&self, mc: &Mutation<'scope>, f: NativeFn, name: &str, reads: Reads) -> JsObject<'scope> {
        self.reading_native(mc, f, &alloc::format!("get {name}"), 0, reads)
    }

    /// The function `name` that gives what `reads` says, as `f` does.
    pub fn reading_native(&self, mc: &Mutation<'scope>, f: NativeFn, name: &str, length: u32, reads: Reads) -> JsObject<'scope> {
        let kind = ObjectKind::Native(Native { reads, ..Native::function(f) });
        let func = ObjectData { kind, proto: Some(self.function_proto), ..ObjectData::default() }.alloc(mc);
        self.name_function(mc, func, name, Some(length));
        func
    }

    pub fn symbol_method(&self, mc: &Mutation<'scope>, target: JsObject<'scope>, key: JsSymbol<'scope>, f: NativeFn, length: u32) -> JsObject<'scope> {
        let func = self.named_native(mc, f, &alloc::format!("[{}]", key.description.as_deref().unwrap_or("")), length);
        target.borrow_mut(mc).define_symbol(key, Property::hidden(Value::Object(func)));
        func
    }

    pub fn method(&self, mc: &Mutation<'scope>, target: JsObject<'scope>, name: &str, f: NativeFn, length: u32) {
        let func = self.named_native(mc, f, name, length);
        target.define(mc, name, Property::hidden(Value::Object(func)));
    }

    pub fn add_fast(&self, mc: &Mutation<'scope>, native: NativeFn, call: FastCall, out: FastOut) {
        self.add_fast_at(mc, native, call, out, false);
    }

    pub fn add_fast_inline(&self, mc: &Mutation<'scope>, native: NativeFn, call: FastCall, out: FastOut) {
        self.add_fast_at(mc, native, call, out, true);
    }

    fn add_fast_at(&self, mc: &Mutation<'scope>, native: NativeFn, call: FastCall, out: FastOut, inline_push: bool) {
        self.fast_builtins.update_with(mc, |table| {
            let mut table = *table;
            table.push(FastBuiltin { native, call, out, inline_push });
            (table, ())
        });
    }

    pub fn indexed_cache_addr(&self) -> u64 {
        u64::try_from(core::ptr::from_ref(&self.indexed_cache).addr()).expect("a context field address fits in a machine word")
    }

    /// Where the number is that [`Self::indexed_fast`] goes by.
    pub fn indexed_stamps() -> *const u64 {
        crate::storage::INDEXED_STAMP.as_ptr()
    }

    pub fn indexed_fast(&self) -> bool {
        let stamp = crate::indexed_stamp();
        let cached = self.indexed_cache.load(Ordering::Relaxed);
        if stamp != 0 && stamp < 1 << 63 && cached & ((1 << 63) - 1) == stamp {
            return cached >> 63 != 0;
        }
        self.indexed_refill(stamp)
    }

    #[cold]
    #[inline(never)]
    fn indexed_refill(&self, stamp: u64) -> bool {
        let clean = self.array_proto.get().anchors_plain_arrays(self.object_proto);
        if stamp != 0 && stamp < 1 << 63 && crate::indexed_stamp() == stamp {
            self.indexed_cache.store(stamp | (u64::from(clean) << 63), Ordering::Relaxed);
        }
        clean
    }
}

pub trait Intrinsics {
    fn install<'scope>(&self, mc: &Mutation<'scope>, context: ScopeLocal<'scope, Context<'scope>>);
}

impl<'scope> Context<'scope> {
    /// The value of `this` outside functions.
    #[inline]
    pub fn global_this(&self) -> JsObject<'scope> {
        self.outer_global.get().unwrap_or(self.global)
    }

    /// The prototypes that constructors give to what they make, always in the same order.
    fn protos(&self) -> alloc::vec::Vec<JsObject<'scope>> {
        let mut all = alloc::vec![
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.number_proto,
            self.boolean_proto,
            self.symbol_proto,
            self.iterator_proto,
            self.generator_proto,
            self.generator_function_proto,
            self.async_function_proto,
            self.async_generator_function_proto,
            self.async_generator_proto,
            self.promise_proto,
            self.regexp_proto,
            self.bigint_proto,
            self.map_proto,
            self.set_proto,
            self.weakmap_proto,
            self.weakset_proto,
            self.date_proto,
            self.weak_ref_proto,
            self.finalization_registry_proto,
            self.disposable_stack_proto,
            self.async_disposable_stack_proto,
            self.shadow_realm_proto,
            self.array_buffer_proto,
            self.shared_array_buffer_proto,
            self.data_view_proto,
        ];
        all.extend(self.error_protos);
        all.extend(self.typed_protos);
        all.extend(self.temporal_protos);
        all.extend(self.intl_protos);
        all
    }

    /// The prototype that `proto` of this realm is in the realm `other`: none if no constructor of the language gives it.
    pub fn counterpart(&self, other: &Self, proto: JsObject<'scope>) -> Option<JsObject<'scope>> {
        let place = self.protos().iter().position(|&p| ScopeLocal::ptr_eq(p, proto))?;
        other.protos().get(place).copied()
    }

    /// Another realm of the agent that `other` belongs to: well-known and registered symbols are the same ones.
    pub fn create_beside(mc: &Mutation<'scope>, other: &Self, intrinsics: &dyn Intrinsics) -> ScopeLocal<'scope, Self> {
        let mut new = Self::new(mc);
        new.symbols = other.symbols;
        new.symbol_registry = other.symbol_registry;
        new.jobs = other.jobs;
        new.rejections = other.rejections;
        let context = mc.alloc(new);
        intrinsics.install(mc, context);
        context
    }

    pub fn create(mc: &Mutation<'scope>, intrinsics: &dyn Intrinsics) -> ScopeLocal<'scope, Self> {
        let context = mc.alloc(Self::new(mc));
        intrinsics.install(mc, context);
        context
    }
}
