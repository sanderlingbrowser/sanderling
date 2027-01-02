//! What a profiler that takes samples has to know of the running code. It only looks: nothing here makes code run or compile in another way, unlike
//! `j8framework::Profiler`, which counts every call and so keeps functions from the short ways.

use alloc::boxed::Box;
use alloc::string::String;

use j8framework::FuncId;

use crate::Executor;

/// A function that was seen in a stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SampledFunction {
    pub name: Box<str>,
    /// The address of its script, or nothing.
    pub file: String,
    /// A number that all functions of its script share.
    pub script: u32,
    /// Where its text begins, counted from 1, or 0 if that is not known.
    pub line: u32,
    pub column: u32,
}

impl Executor<'_> {
    /// Calls `each` for the functions that run, the innermost first, with the function's number and the place in its code. A number is never given to
    /// another function.
    pub fn running_functions(&self, most: usize, mut each: impl FnMut(u32, u32)) {
        for (_, frame) in self.frames().take(most) {
            // SAFETY: a frame's code lives as long as the frame.
            let id = unsafe { frame.loaded.get() }.id;
            each(id.0, u32::try_from(frame.insn).unwrap_or(u32::MAX));
        }
    }

    /// None if the function is gone.
    pub fn sampled_function(&self, function: u32) -> Option<SampledFunction> {
        let loaded = self.live_function(FuncId(function))?;
        let known = (loaded.source.start != u32::MAX).then_some(loaded.source.start);
        let (line, column) = known.zip(loaded.script()).map_or((0, 0), |(at, script)| script.locate(at));
        Some(SampledFunction { name: loaded.info.name.as_str().into(), file: self.referrer(loaded.base), script: loaded.base, line, column })
    }

    /// The line of a place in the code of a function that runs, counted from 1, or 0 if that is not known.
    pub fn sampled_line(&self, function: u32, at: u32) -> u32 {
        let Some(loaded) = self.live_function(FuncId(function)) else { return 0 };
        self.bytecode_of(loaded).position_at(at).zip(loaded.script()).map_or(0, |(position, script)| script.locate(position.source).0)
    }
}
