/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Compiled scripts kept for the next page that loads the same text.
//!
//! Each runtime has its own. Servo runs only pages of one site in a runtime, so a page cannot tell
//! from how fast a script compiles whether another site has loaded it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use j8::bytecode::Unit;
use j8::compiler::{Compile as _, DebugInfo};

use super::*;

/// A compiled script or module.
#[derive(Clone)]
pub(crate) struct Made {
    pub text: f::ScriptText,
    unit: Arc<RwLock<Unit>>,
    /// For a module.
    pub info: Option<Arc<f::ModuleInfo>>,
}

impl Made {
    pub fn unit(&self) -> Unit {
        self.unit.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The scripts of a runtime, the last used one at the end. Any thread may compile for it.
#[derive(Default)]
pub(crate) struct Scripts {
    made: Mutex<Vec<Made>>,
    /// Whether the runtime has a debugger, which has to know more of them.
    has_debugger: bool,
}

impl Scripts {
    /// Shorter ones compile about as fast as they are found.
    const SHORTEST: usize = 1 << 10;
    /// The most text kept.
    const MOST: usize = 16 << 20;

    pub fn new(has_debugger: bool) -> Self {
        Self { made: Mutex::default(), has_debugger }
    }

    pub fn debug_info(&self) -> DebugInfo {
        debug::info(self.has_debugger)
    }

    pub fn script(&self, line: u32, text: &str, file: &str) -> Result<Made, f::Error> {
        self.find_or_make(line, text, false, |text| {
            Ok((Unit::compile_lazily(text, file, self.debug_info())?, None))
        })
    }

    pub fn module(&self, line: u32, text: &str, file: &str) -> Result<Made, f::Error> {
        self.find_or_make(line, text, true, |text| {
            let (unit, info) = Unit::compile_module_lazily(text, file, self.debug_info())?;
            Ok((unit, Some(Arc::new(info))))
        })
    }

    /// Lets go of the code that can be compiled again, as most of it ran only while its page loaded.
    pub fn forget(&self) {
        for made in &*self.made() {
            made.unit.write().unwrap_or_else(PoisonError::into_inner).forget();
        }
    }

    fn made(&self) -> MutexGuard<'_, Vec<Made>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, line: u32, text: &str, module: bool) -> Option<Made> {
        let before = line.saturating_sub(1) as usize;
        let mut made = self.made();
        let at = made.iter().position(|m| {
            // The lines before the text are empty ones (see `padded`).
            m.info.is_some() == module
                && m.text.len() == before + text.len()
                && {
                    let there = m.text.read();
                    there.as_bytes()[before..] == *text.as_bytes()
                        && there.as_bytes()[..before].iter().all(|&b| b == b'\n')
                }
        })?;
        let found = made.remove(at);
        made.push(found.clone());
        Some(found)
    }

    fn find_or_make(
        &self,
        line: u32,
        text: &str,
        module: bool,
        make: impl FnOnce(&f::ScriptText) -> Result<(Unit, Option<Arc<f::ModuleInfo>>), f::Error>,
    ) -> Result<Made, f::Error> {
        let kept = (Self::SHORTEST..=Self::MOST).contains(&text.len());
        if let Some(found) = kept.then(|| self.find(line, text, module)).flatten() {
            return Ok(found);
        }
        let text = padded(line, text);
        let (unit, info) = make(&text)?;
        let new = Made { text, unit: Arc::new(RwLock::new(unit)), info };
        if kept {
            let mut made = self.made();
            made.push(new.clone());
            let mut room = Self::MOST;
            let keep = made.iter().rev().take_while(|m| {
                let fits = m.text.len() <= room;
                room = room.saturating_sub(m.text.len());
                fits
            });
            let old = made.len() - keep.count();
            made.drain(..old);
        }
        Ok(new)
    }
}
