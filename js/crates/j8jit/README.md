# j8jit

**English** · [简体中文](README.zh-CN.md)

The JIT of [j8](https://github.com/0x00-Community/j8) (x86-64 Unix and Windows, AArch64 Linux). It owns bytecode ⇒ machine code and the JIT
scheduling itself: it implements the executor's `Tier`; hot functions and hot loops are built into a speculative SSA graph
(`j8graph`, `j8ir`), which becomes machine code through mliruno, is loaded into executable memory and runs in place
of interpretation.

```text
j8bytecode ─ j8graph ─▶ graph ─ j8codegen: llvm.func, mliruno ─▶ machine code (x86-64, AArch64)
```

[mliruno](https://crates.io/crates/mliruno) compiles a function as a whole, registers included. There is no other code
generator: a graph it cannot compile stays in the interpreter.

```text
calls / iterations below the threshold  ⇒ count, interpret as usual
threshold reached                       ⇒ compile (a failure is remembered and never retried)
entering the frame                      ⇒ run the machine code on this frame's registers
a loop back-jump                        ⇒ switch into machine code at that loop header (OSR)
stopped before some instruction         ⇒ the interpreter continues from there
```

## Usage

```rust
use std::rc::Rc;
let executor = j8executor::Executor::default().with_tier(Rc::new(j8jit::Jit::default()));
```

`Jit::from(n)` sets the call threshold (`Jit::THRESHOLD` = 8000 by default; 0 compiles every function on its first call). `dune --jit` and `J8_TEST262_JIT=1` turn it on.

## WebAssembly

The same `Jit` compiles WebAssembly: an executor with it runs hot wasm functions in machine code, with nothing more to
set up (`Tier::wasm`; without an executor, `WasmStore::with_tier`).
It uses the same graph builder, back end, threads and threshold as JavaScript. A function compiles after that many calls or
taken loop back edges; a hot loop enters the machine code at its header with the interpreter's registers (on-stack
replacement). Scalar arithmetic, constants, branches, `br_table`, `select`, number globals and linear-memory loads and
stores are machine code. A call to a function of the same module goes straight to its machine code while the native stack
has room, else through the interpreter; `call_indirect`, `call_ref` and reference globals have callbacks of their own.
Anything else (tables, GC, SIMD, throws) is one interpreter step on the same registers. Functions that have exception
handlers or use `br_on_cast` stay interpreted.

## License

BSD-3-Clause, as part of [j8](https://github.com/0x00-Community/j8).
