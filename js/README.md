<a id="top"></a>
<div align="center">

# j8

### V8, rewritten in Rust.
**A bytecode interpreter, a JIT and a parallel garbage-collected heap ([paragc](https://crates.io/crates/paragc)).**

[![Rust](https://img.shields.io/badge/Rust-100%25-orange?style=for-the-badge&logo=rust)](https://www.rust-lang.org)
[![test262](https://img.shields.io/badge/test262-43%2C983%20passing-success?style=for-the-badge)](#test262)
[![License](https://img.shields.io/badge/License-BSD--3--Clause-brightgreen?style=for-the-badge)](#license)

English · [简体中文](README.zh-CN.md)

</div>

---

## What is j8

A JavaScript engine in Rust, layered like V8:

- **Bytecode:** all JS (including `eval` and `Function`) compiles to fixed-width three-address bytecode, the same instruction set WebAssembly compiles to. There is no AST interpreter.
- **JIT:** hot functions and loops become a speculative SSA graph, emitted as x86-64 or AArch64 machine code.
- **Heap:** [paragc](https://crates.io/crates/paragc). There is no `'static` and no global state.
- **Parsing:** oxc.

Core ECMAScript is covered except what [PLAN.md](PLAN.md) puts out of scope (Temporal, ShadowRealm, …).
`Intl` (Collator, NumberFormat, DateTimeFormat, PluralRules, ListFormat, Segmenter, Locale, RelativeTimeFormat, DisplayNames, DurationFormat) is the opt-in `intl` feature, built on ICU4X.

| Check | Result |
| --- | --- |
| test262 baseline | **43,983** passing, interpreter and JIT, no regression allowed |
| vs V8 jitless | **0.4×** the time (geometric mean over 11 benchmarks) |
| vs V8 (with JIT) | **1.1×** the time, see [benchmark.md](samples/benchv8/benchmark.md) |

## Install

j8 0.7 needs nightly Rust, 2026-11-20 or later; the repository builds with `nightly-2026-12-17`.

```sh
cargo add j8                                    # executor + builtins + standard platform
cargo add j8 --features jit                     # plus the JIT (x86-64 Unix / Windows, AArch64 Linux)
cargo add j8 --features intl                    # plus Intl and the host time zone for Date (ICU4X data, about 7 MB)
cargo add j8 --features crossheap               # Linux: share heap objects across processes
cargo add j8 --no-default-features --features compiler   # JS ⇒ bytecode only
```

```rust
use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

let platform = DefaultPlatform::default();
let mut isolate = Isolate::new(&platform, CreateParams::default());
let executor = Executor::default();
let cx = isolate.create_context(&Builtins);
let result = executor.eval(&mut isolate, &cx, &Source { text: "1 + 2 * 3", file: "a.js" })?;
isolate.enter(&cx, &executor, |scope| {
    let v = scope.local(&result);
});
```

Binding Rust types to JS: `#[j8::class]` / `#[j8::object]` / `#[j8::function]`, see [crates/j8macros/USAGE.md](crates/j8macros/USAGE.md).
Writing a host: [EMBEDDING.md](EMBEDDING.md). Internals: [the book](https://j8.app238.com).

## Quick start

```sh
cd samples/workerd && cargo run -- examples/counter.js --bind COUNTER=Counter --request "GET /c/inc?name=a"
J8_LIST='let s = 0; for (let i = 0; i < 10; i++) s += i; s' cargo test -p j8compiler list -- --ignored --nocapture
cd samples/benchv8 && cargo run --release                   # benchmarks against V8
```

## Crates

| crate | Role |
|---|---|
| `j8` | Root package: re-exports the crates below by feature, plus the binding macros |
| `j8framework` | Core types and traits: `Isolate`, `Scope`, `Context`, `Value`, `Platform`, `Intrinsics`, JS operation semantics |
| `j8bytecode` | The instruction set shared by JS and WebAssembly, text assembler / printer |
| `j8compiler` | JS ⇒ bytecode |
| `j8executor` | Bytecode executor, event loops |
| `j8jit` | The JIT tier |
| `j8builtins` | Built-in objects |
| `j8platform` | `DefaultPlatform`: thread pool, clock |
| `j8binding` / `j8macros` | Rust ⇄ JS bindings |
| `j8napi` | Node-API |
| `j8taskqueue` / `j8lockfree` | Lock-free task queue and data structures |

`samples/*` are separate packages that depend on the published `j8`. dune, the Node-compatible runtime built on j8, lives in its own repository: [0x00-Community/dune](https://github.com/0x00-Community/dune).

## test262

```sh
git submodule update --init
cargo test --release --test test262                          # the baseline (tests/test262.passing), fails on any drop
cargo test --release --test test262 -- built-ins/Math         # some directories
J8_TEST262_JIT=1      cargo test --release --test test262     # with the JIT on every function
J8_TEST262_JIT=bg64   cargo test --release --test test262     # compiled in the background from 64 calls or rounds on
J8_TEST262_VERBOSE=1  cargo test --release --test test262 -- <path>   # why each test failed
J8_TEST262_UPDATE=1   cargo test --release --test test262 -- <path>   # write results back to the baseline
```

## WebAssembly spec tests

`tests/wasm-testsuite` is the [WebAssembly/testsuite](https://github.com/WebAssembly/testsuite) submodule; its top-level
`.wast` files are WebAssembly 3.0 core (65,244 directives). The interpreter (#70) passes all of them: SIMD and relaxed SIMD, GC
(structs, arrays, i31, casts, recursive type groups) and exception handling.

```sh
cargo test --release --test wasmspec                         # the baseline (tests/wasmspec.passing), fails on any drop
cargo test --release --test wasmspec -- simd_ i32            # files starting with these names
J8_WASMSPEC_VERBOSE=1 cargo test --release --test wasmspec   # list failing directives
J8_WASMSPEC_UPDATE=1  cargo test --release --test wasmspec   # write results back to the baseline
J8_WASMSPEC_COLLECT=1 cargo test --release --test wasmspec   # a full collection after every directive (checks GC roots)
J8_WASM_JIT=1         cargo test --release --test wasmspec   # every function through the wasm JIT on its first call
```

The `WebAssembly` JavaScript API is checked against `tests/wasm-jsapi`, the JS API tests of
[WebAssembly/spec](https://github.com/WebAssembly/spec/tree/main/test/js-api) (the upstream of WPT `wasm/jsapi`), run
with a small testharness (`tests/wasmjsapi.harness.js`), each file in its own process: 1,053 of 1,111 subtests pass.
`j8::Runtime` (and so dune) installs `WebAssembly` on every context; with the JS JIT on, wasm goes through the wasm JIT too.

```sh
cargo test --release --test wasmjsapi                          # the baseline (tests/wasmjsapi.passing)
J8_WASMJSAPI_VERBOSE=1 cargo test --release --test wasmjsapi   # list failing subtests
J8_WASMJSAPI_UPDATE=1  cargo test --release --test wasmjsapi   # write results back to the baseline
J8_WASMJSAPI_JIT=1     cargo test --release --test wasmjsapi   # with the wasm JIT
```

## Conventions

- Private `mod`s, flat `pub use` exports; no `pub mod`
- No `static` / `'static` (except `&'static str` in enums)
- Strings become enums right after deserialization; conversions go through `From` / `TryFrom`
- No comments in source files; documentation lives in the READMEs and the book

## License

BSD-3-Clause.

<div align="center">

[Back to top](#top) · [简体中文](README.zh-CN.md)

</div>
