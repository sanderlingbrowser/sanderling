//! Objects as they are when they were just made, for machine code to make more of them.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::mem::MaybeUninit;

use paragc::Tlab;

use crate::{JsEnv, JsObject, Layout, Scope, ScopeLocal, Trace, Value, ValueCell};

/// What an [`Image`] is of: one object, and maybe another that only it refers to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ImageKind {
    /// Nothing is known.
    #[default]
    None,
    /// An object by itself.
    Single,
    /// An object with more properties than are in it.
    Store,
    /// An array with elements.
    Elements,
    /// A function, and where it says what it runs and in which context.
    Function,
    /// A context, which has another above it.
    Context,
    /// As the last two, but outside of all contexts.
    OuterFunction,
    OuterContext,
}

/// How an [`Image`] is made up: machine code is only good for others of the same form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub kind: ImageKind,
    /// How many words each of the two objects has.
    pub first: u16,
    pub second: u16,
}

impl Form {
    /// The most words of an image.
    const MOST: usize = 96;

    pub const fn number(self) -> u64 {
        (self.kind as u64) << 32 | (self.first as u64) << 16 | self.second as u64
    }

    /// The words of both objects.
    pub const fn words(self) -> usize {
        self.first as usize + self.second as usize
    }

    /// Where the first object refers to the second one, in bytes: there the image has the distance from its start.
    pub const fn link(self) -> Option<usize> {
        match self.kind {
            ImageKind::Store => Some(Layout::ROOM_HEADER + Layout::OBJECT_STORE),
            ImageKind::Elements => Some(Layout::ROOM_HEADER + Layout::ARRAY_ROOT),
            ImageKind::Function | ImageKind::OuterFunction => Some(Layout::ROOM_HEADER + Layout::OBJECT_CALL),
            ImageKind::None | ImageKind::Single | ImageKind::Context | ImageKind::OuterContext => None,
        }
    }

    /// Whether there was no context that the object could be made in.
    pub const fn is_outer(self) -> bool {
        matches!(self.kind, ImageKind::OuterFunction | ImageKind::OuterContext)
    }

    /// Where the address of the context goes that the object is made in, in bytes.
    pub const fn context(self) -> Option<usize> {
        match self.kind {
            ImageKind::Function => Some(self.first as usize * 8 + Layout::ROOM_HEADER + Layout::FAST_CLOSURE + Layout::CLOSURE_ENV),
            ImageKind::Context => Some(Layout::ROOM_HEADER + Layout::ENV_PARENT),
            _ => None,
        }
    }
}

/// The memory of what an instruction made the last time, before anything was done with it. It says where other objects are, but keeps none of them
/// alive, so it is only good until the next collection, and only in the realm it was made in.
#[repr(C)]
pub struct Image {
    /// See [`crate::Mutation::generation`].
    generation: Cell<u64>,
    realm: Cell<usize>,
    form: Cell<u64>,
    words: Cell<*const MaybeUninit<u64>>,
    /// What `words` is in, and how the image is made up.
    kept: RefCell<Box<[MaybeUninit<u64>]>>,
    parts: Cell<Form>,
}

impl Default for Image {
    fn default() -> Self {
        Self { generation: Cell::new(Self::NEVER), realm: Cell::new(0), form: Cell::new(0), words: Cell::new(core::ptr::null()), kept: RefCell::default(), parts: Cell::default() }
    }
}

impl Image {
    pub const GENERATION: usize = core::mem::offset_of!(Self, generation);
    pub const REALM: usize = core::mem::offset_of!(Self, realm);
    pub const FORM: usize = core::mem::offset_of!(Self, form);
    pub const WORDS: usize = core::mem::offset_of!(Self, words);

    /// Nothing was made yet, or only once: most of what makes something does that only once.
    const NEVER: u64 = u64::MAX;
    const ONCE: u64 = u64::MAX - 1;

    /// What stands for the realm: where that has the prototype of strings, which machine code knows.
    fn realm(a: &Scope<'_, '_>) -> usize {
        core::ptr::from_ref(&a.context.string_proto).addr()
    }

    pub fn form(&self) -> Form {
        self.parts.get()
    }

    /// `v` was just made, in `context` if that is given, and nothing else was done to it.
    #[inline]
    pub fn note<'scope>(&self, a: &Scope<'scope, '_>, v: Value<'scope>, context: Option<JsEnv<'scope>>) {
        if Layout::PLAIN_WRITES && (self.generation.get() != a.mc.generation() || self.realm.get() != Self::realm(a)) {
            self.take(a, v, context);
        }
    }

    #[cold]
    fn take<'scope>(&self, a: &Scope<'scope, '_>, v: Value<'scope>, context: Option<JsEnv<'scope>>) {
        if self.generation.get() == Self::NEVER {
            return self.generation.set(Self::ONCE);
        }
        let mut words = self.kept.borrow_mut();
        let mut made = core::mem::take(&mut *words).into_vec();
        made.clear();
        self.generation.set(Self::ONCE);
        let form = match v.as_context() {
            Some(env) => Self::of_context(env, context.is_none(), &mut made),
            None => v.as_object().and_then(|o| Self::of_object(o, context, &mut made)),
        };
        let Some(form) = form.filter(|form| form.words() == made.len() && made.len() <= Form::MOST) else { return self.parts.set(Form::default()) };
        *words = made.into_boxed_slice();
        self.words.set(words.as_ptr());
        self.parts.set(form);
        self.form.set(form.number());
        self.realm.set(Self::realm(a));
        self.generation.set(a.mc.generation());
    }

    /// Appends the memory of `x`, and says how many words that is.
    fn add<T: Trace>(x: ScopeLocal<'_, T>, to: &mut Vec<MaybeUninit<u64>>) -> Option<u16> {
        // SAFETY: it is an object of the heap, and was just made.
        let words = unsafe { Tlab::image(x.as_ptr().cast()) }?;
        to.extend_from_slice(words);
        u16::try_from(words.len()).ok()
    }

    fn of_object<'scope>(o: JsObject<'scope>, context: Option<JsEnv<'scope>>, to: &mut Vec<MaybeUninit<u64>>) -> Option<Form> {
        let d = o.get();
        // Another object that this one has would be that of all others too.
        if !d.is_bare() || d.props().is_dict() || (0..d.props().len()).any(|i| d.props().raw(i).is_none_or(|v| v.as_object().is_some() || v.as_accessor().is_some())) {
            return None;
        }
        let first = Self::add(o, to)?;
        let single = Form { kind: ImageKind::Single, first, second: 0 };
        let (closure, store, elements) = (d.closure(), d.props().leaf()?, d.elements().leaf()?);
        let (form, from) = match (closure, store, elements) {
            (None, None, None) => return Some(single),
            (Some(c), None, None) if c.env.map(ScopeLocal::as_ptr) == context.map(ScopeLocal::as_ptr) => {
                let call = d.call_data()?;
                (Form { kind: if context.is_some() { ImageKind::Function } else { ImageKind::OuterFunction }, first, second: Self::add(call, to)? }, call.as_ptr().addr())
            }
            (None, Some(leaf), None) => (Form { kind: ImageKind::Store, first, second: Self::add(leaf, to)? }, leaf.as_ptr().addr()),
            (None, None, Some(leaf)) if d.elements().iter().all(|v| v.as_object().is_none()) => {
                (Form { kind: ImageKind::Elements, first, second: Self::add(leaf, to)? }, leaf.as_ptr().addr())
            }
            _ => return None,
        };
        let link = to.get_mut(form.link()? / 8)?;
        // SAFETY: a reference of the first object, which is all there.
        let word = unsafe { link.assume_init() };
        // What a reference has in its upper bits stays.
        *link = MaybeUninit::new(word.wrapping_sub(from as u64).wrapping_add((usize::from(first) * 8 + Layout::ROOM_HEADER) as u64));
        Some(form)
    }

    fn of_context<'scope>(env: JsEnv<'scope>, outer: bool, to: &mut Vec<MaybeUninit<u64>>) -> Option<Form> {
        let plain = env.get().is_inline() && env.get().extension.is_none() && env.get().values().iter().all(|v| v.as_object().is_none());
        if !plain {
            return None;
        }
        Some(Form { kind: if outer { ImageKind::OuterContext } else { ImageKind::Context }, first: Self::add(env, to)?, second: 0 })
    }
}

const _: () = assert!(!crate::Layout::PLAIN_WRITES || size_of::<ValueCell<'static>>() == size_of::<u64>());
