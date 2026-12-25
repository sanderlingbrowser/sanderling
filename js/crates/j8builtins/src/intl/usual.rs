use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use j8framework::{Error, Scope, Value};

use crate::Args;

/// How many of each kind are kept.
const KEPT: usize = 4;

/// What a formatter without options depends on.
#[derive(Clone, PartialEq)]
struct Asked<K> {
    /// The language that the script names, if any.
    locale: Option<String>,
    host: Option<String>,
    zone: Option<String>,
    kind: K,
}

/// The formatters that `toLocaleString` and its like made last without options. Tables call them for each cell, and to make one takes far
/// longer than to use it.
pub(crate) struct Usual<K, F>(RefCell<Vec<(Asked<K>, Rc<F>)>>);

impl<K: PartialEq, F> Usual<K, F> {
    pub(crate) const fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }

    /// The formatter for the arguments `args`, made with `make` unless it is there. Nothing that a script could notice is left out: without
    /// options, and with a language that is text or missing, no code of a script runs.
    pub(crate) fn get<'scope, 'p>(&self, a: &mut Scope<'scope, 'p>, kind: K, args: &[Value<'scope>], make: impl FnOnce(&mut Scope<'scope, 'p>) -> Result<F, Error>) -> Result<Rc<F>, Error> {
        let locale = args.at(0);
        let named = locale.as_string();
        if args.at(1) != Value::Undefined || (named.is_none() && locale != Value::Undefined) {
            return make(a).map(Rc::new);
        }
        let asked = Asked { locale: named.map(|name| String::from(name.as_str())), host: a.platform.locale(), zone: a.platform.time_zone(), kind };
        if let Some(found) = self.0.borrow().iter().find(|(of, _)| *of == asked).map(|(_, f)| Rc::clone(f)) {
            return Ok(found);
        }
        let made = Rc::new(make(a)?);
        let mut kept = self.0.borrow_mut();
        if kept.len() == KEPT {
            kept.remove(0);
        }
        kept.push((asked, Rc::clone(&made)));
        Ok(made)
    }
}
