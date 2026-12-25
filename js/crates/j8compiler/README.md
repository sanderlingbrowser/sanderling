# j8compiler

**English** · [简体中文](README.zh-CN.md)

The compiler of [j8](https://github.com/0x00-Community/j8): JavaScript ⇒ j8 bytecode (`j8bytecode::Unit`), parsed
with [oxc](https://oxc.rs). Every piece of JS goes through here before it runs — scripts, ES modules, and dynamic code
(`eval`, `Function`); there is no AST interpreter.

WebAssembly goes the same way: `CompileWasm::compile_wasm` validates a binary module with
[wasmparser](https://crates.io/crates/wasmparser) (WebAssembly 3.0 features) and turns every function body into
j8's WebAssembly register bytecode (`j8bytecode::WasmModule`). Each operand-stack slot is a fixed register above the
locals, so block results already sit where they are expected; only branches move values. `local.get` pushes a
reference to the local rather than a copy (materialized only before control flow, calls or a write to that local), and
`local.set` right after an instruction retargets that instruction's destination to the local. Constant expressions
(global / table initializers, segment offsets and elements) are compiled into small functions too. Types keep their
recursive groups and declared supertypes; `try_table` becomes a handler table plus one landing stub per catch clause.

```text
source ─ oxc parser + semantic checks ─▶ AST ─ scope resolution ─ code generation ─ peephole fusion ─▶ Module
```

## Usage

```rust
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};

let unit = j8bytecode::Unit::compile(&Source { text: "1 + 2", file: "a.js" }, CodeKind::Script, DebugInfo::Omit)?;
let (unit, info) = j8bytecode::Unit::compile_module(&source, DebugInfo::Omit)?;  // an ES module plus its imports / exports
```

`Compile::compile_direct` compiles direct-eval code against the call site's scope table. `DebugInfo::Record` also keeps
statement positions and local variable names for a debugger (`Code::debug`). `j8executor` calls all of
these itself; embedders normally don't.

## License

BSD-3-Clause, as part of [j8](https://github.com/0x00-Community/j8).
