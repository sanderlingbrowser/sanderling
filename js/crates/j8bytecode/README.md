# j8bytecode

**English** · [简体中文](README.zh-CN.md)

The instruction set of [j8](https://github.com/0x00-Community/j8) (Discussion #153), shared by JavaScript and
WebAssembly. It only defines the code; JavaScript / WebAssembly ⇒ code is `j8compiler`. It is the dependency root of
j8: it depends on no other j8 crate (only the `j8macros` procedural macros).

- An instruction is one 64-bit word `[b:16][a:16][d:16][op:12][fmt:2][0:2]` (`Insn`); the formats are R (`d, a,
  b`), I (`d, a, imm16`), B (`a, b, off16`) and U (`d, imm32`)
- `Op` lists every operation by hand in `src/isa.rs`; `#[j8macros::isa]` generates its table (`spec()`: format,
  extension, mnemonic, operand kinds) and `from_wasm()`, the operation a WebAssembly opcode becomes
- A function is a `Code`: its instructions, the constant pool (`Constant`), handlers, positions and register count;
  a `Unit` holds the functions of a script or module
- `Asm` prints and parses the text form
- `Runtime`, `Intrinsic`, `NativeContextIndex`, `FunctionKind`, `ScopeType` and `VariableMode` are the V8 notions the
  compiler and executor share, listed by hand (only what j8 uses)

## License

BSD-3-Clause, as part of [j8](https://github.com/0x00-Community/j8).
