//! WebAssembly functions: a hot one's graphs (`j8graph`) are compiled and placed like a JavaScript function's, and the
//! executor calls the code.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

use j8executor::{Compiled, WasmJitFunction, WasmMachine};

use crate::background::Answer;
use crate::js::{Jit, Work};

/// A function that is being compiled in the background.
pub struct Pending {
    /// Keeps the address that names it its own (`WasmJitFunction::owner`).
    #[expect(dead_code, reason = "held, not read")]
    owner: Arc<dyn Any + Send + Sync>,
    answer: Answer<Machine>,
}

/// The machine code of a function's graphs.
type Machine = Result<Vec<Vec<u8>>, alloc::string::String>;

impl Jit {
    pub(crate) fn wasm_code(&self, f: &WasmJitFunction<'_>) -> Compiled<WasmMachine> {
        let made = match self.take_wasm(f.this) {
            Some(mut p) => match p.answer.try_take() {
                Some(made) => made,
                None => {
                    self.keep_wasm(f.this, p);
                    return Compiled::Later;
                }
            },
            None => {
                let Some(graphs) = j8graph::wasm_graphs(f, self.logs()) else { return Compiled::Never };
                match self.work(move |backend| backend.wasm(&graphs)) {
                    Work::Done(made) => made,
                    Work::Later(answer) => {
                        self.keep_wasm(f.this, Pending { owner: Arc::clone(&f.owner), answer });
                        return Compiled::Later;
                    }
                }
            }
        };
        self.place_wasm(made).map_or(Compiled::Never, Compiled::Ready)
    }

    fn place_wasm(&self, made: Option<Machine>) -> Option<WasmMachine> {
        let codes = match made? {
            Ok(codes) => codes,
            Err(e) => {
                if self.logs() {
                    std::eprintln!("j8jit: wasm function did not compile: {e}");
                }
                return None;
            }
        };
        let entries: Vec<u64> = codes.iter().map(|code| self.place(code)).collect::<Option<_>>()?;
        let call = *entries.first()?;
        Some(WasmMachine { call, osr: entries.get(1).copied().unwrap_or(call) })
    }
}
