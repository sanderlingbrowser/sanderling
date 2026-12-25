use core::hash::BuildHasher;
use core::marker::PhantomData;
use core::ops::Deref;

use hashbrown::HashTable;
use rustc_hash::FxBuildHasher;

pub(crate) trait Named<'a> {
    fn name(&self) -> &'a str;
}

impl<'a, T> Named<'a> for (&'a str, T) {
    fn name(&self) -> &'a str {
        self.0
    }
}

const MANY: usize = 16;

/// Entries looked up by name; the first of a name wins. Most scopes have a few, and reading along them is quickest.
/// The top level of a bundle has thousands, so past [`MANY`] they are indexed too.
#[derive(Clone)]
pub(crate) struct Names<'a, T> {
    entries: Vec<T>,
    /// Places in `entries`.
    index: HashTable<u32>,
    _names: PhantomData<&'a str>,
}

impl<T> Default for Names<'_, T> {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl<T> Names<'_, T> {
    pub fn with_capacity(entries: usize) -> Self {
        Self { entries: Vec::with_capacity(entries), index: HashTable::new(), _names: PhantomData }
    }
}

impl<'a, T: Named<'a>> Names<'a, T> {
    /// Gives back the room that is left, for names that last.
    pub fn finished(mut self) -> Self {
        self.entries.shrink_to_fit();
        let entries = &self.entries;
        self.index.shrink_to_fit(|&at| Self::hash(entries[at as usize].name()));
        self
    }

    fn hash(name: &str) -> u64 {
        FxBuildHasher.hash_one(name)
    }

    pub fn push(&mut self, entry: T) {
        let at = self.entries.len();
        self.entries.push(entry);
        if at >= MANY {
            let new = if at == MANY { 0 } else { at };
            let Self { entries, index, .. } = self;
            for (at, entry) in entries.iter().enumerate().skip(new) {
                let name = entry.name();
                let found = index.entry(Self::hash(name), |&at| entries[at as usize].name() == name, |&at| Self::hash(entries[at as usize].name()));
                found.or_insert(u32::try_from(at).expect("fewer names than bytes of a script"));
            }
        }
    }

    fn position(&self, name: &str) -> Option<usize> {
        if self.entries.len() > MANY { self.index.find(Self::hash(name), |&at| self.entries[at as usize].name() == name).map(|&at| at as usize) } else { self.entries.iter().position(|e| e.name() == name) }
    }

    pub fn get(&self, name: &str) -> Option<&T> {
        self.position(name).map(|at| &self.entries[at])
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut T> {
        self.position(name).map(|at| &mut self.entries[at])
    }
}

impl<T> Deref for Names<'_, T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.entries
    }
}

impl<'a, T: Named<'a>> FromIterator<T> for Names<'a, T> {
    fn from_iter<I: IntoIterator<Item = T>>(entries: I) -> Self {
        let entries = entries.into_iter();
        let mut names = Self::with_capacity(entries.size_hint().0);
        entries.for_each(|entry| names.push(entry));
        names
    }
}

impl<'a, T: Named<'a>, const N: usize> From<[T; N]> for Names<'a, T> {
    fn from(entries: [T; N]) -> Self {
        entries.into_iter().collect()
    }
}

impl<'n, T> IntoIterator for &'n Names<'_, T> {
    type Item = &'n T;
    type IntoIter = core::slice::Iter<'n, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_of_a_name_is_found_below_and_above_the_index() {
        let text: Vec<String> = (0..MANY * 3).map(|n| format!("n{}", n % (MANY + 5))).collect();
        let mut names = Names::default();
        for (at, name) in text.iter().enumerate() {
            names.push((name.as_str(), at));
            for name in &text {
                let first = text[..=at].iter().position(|t| t == name);
                assert_eq!(names.get(name).map(|n| n.1), first, "{name} among {} names", at + 1);
            }
            assert!(names.get("absent").is_none());
        }
        names.get_mut("n3").expect("a name to change").1 = 99;
        assert_eq!(names.get("n3").map(|n| n.1), Some(99));
        assert_eq!(names.len(), text.len());
    }
}
