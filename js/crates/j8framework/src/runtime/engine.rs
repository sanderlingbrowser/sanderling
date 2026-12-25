use alloc::format;
use alloc::string::String;

use crate::Error;

#[derive(Clone, Copy, Debug)]
pub struct Source<'s> {
    pub text: &'s str,
    pub file: &'s str,
}

impl Source<'_> {
    pub fn at(&self, offset: u32) -> String {
        let before = &self.text[..(offset as usize).min(self.text.len())];
        let line = before.matches('\n').count() + 1;
        let col = before.rfind('\n').map_or(before.len(), |i| before.len() - i - 1) + 1;
        format!("{}:{line}:{col}", self.file)
    }

    /// The line and column of `offset`, from 1 and in UTF-16 units, for reports.
    fn place(&self, offset: usize) -> (u32, u32) {
        let before = &self.text.as_bytes()[..offset.min(self.text.len())];
        let start = before.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let line = before[..start].iter().filter(|&&b| b == b'\n').count() + 1;
        // Four bytes are two units; bytes that continue a character are none.
        let units: usize = before[start..].iter().map(|&b| usize::from(b & 0xc0 != 0x80) + usize::from(b >= 0xf0)).sum();
        (line as u32, units as u32 + 1)
    }

    pub fn syntax(&self, offset: Option<usize>, message: impl core::fmt::Display) -> Error {
        Error::Syntax(format!("{}: {message}", self.file), offset.map(|o| self.place(o)))
    }

    pub fn unsupported(&self, offset: u32, what: &str) -> Error {
        Error::Unsupported(format!("{}: {what}", self.at(offset)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptKind {
    Classic,
    Shared,
    Module,
    /// A host's entry module: a self-contained module (no static imports) that is evaluated synchronously and whose
    /// default export is then called with the realm's host object (`Scope::host_object`). Its record is private:
    /// no specifier resolves to it. The call's result is treated like a module's evaluation promise.
    Entry,
}
