//! The private names of the classes being compiled.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Private {
    Field,
    Method { statik: bool },
    Accessor { statik: bool, get: bool, set: bool },
}

pub struct ClassInfo<'a> {
    pub privates: Vec<(&'a str, Private)>,
    pub brands: [&'a str; 2],
    pub brand: bool,
    pub fields: bool,
}
