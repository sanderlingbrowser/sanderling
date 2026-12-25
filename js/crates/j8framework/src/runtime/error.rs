use alloc::string::String;
use core::fmt;

#[derive(Debug)]
pub enum Error {
    /// With the line and column that the compiler stopped at, both from 1, if it is known.
    Syntax(String, Option<(u32, u32)>),
    /// A limit is passed, before there is a scope to throw in.
    Range(String),
    Unsupported(String),
    Exception,
    Parked(u64),
    Terminated,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax(m, _) => write!(f, "syntax error: {m}"),
            Error::Range(m) => write!(f, "range error: {m}"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
            Error::Exception | Error::Parked(_) => f.write_str("uncaught exception"),
            Error::Terminated => f.write_str("execution terminated"),
        }
    }
}

impl core::error::Error for Error {}
