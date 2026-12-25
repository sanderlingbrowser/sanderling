# j8bytecode

[English](README.md) · **简体中文**

[j8](https://github.com/0x00-Community/j8) 的指令集（Discussion #153），JavaScript 与 WebAssembly 共用。只定义代码，
JavaScript / WebAssembly ⇒ 代码归 `j8compiler`。它是 j8 的依赖根：不依赖任何其他 j8 crate（只用 `j8macros` 过程宏）。

- 一条指令是一个 64 位字 `[b:16][a:16][d:16][op:12][fmt:2][0:2]`（`Insn`）；格式有 R（`d, a, b`）、I（`d, a,
  imm16`）、B（`a, b, off16`）、U（`d, imm32`）
- `Op` 在 `src/isa.rs` 里逐个手写全部操作；`#[j8macros::isa]` 生成操作表（`spec()`：格式、扩展、层级、助记符、操作数种类）
  和 `from_wasm()`（WebAssembly 操作码对应的操作）
- 一个函数是一个 `Code`：指令、常量池（`Constant`）、处理器表、位置表和寄存器数；`Unit` 装一个脚本或模块的全部函数
- `Asm` 打印和解析文本形式
- `Runtime`、`Intrinsic`、`NativeContextIndex`、`FunctionKind`、`ScopeType`、`VariableMode` 是编译器和执行器共用的 V8
  概念，手写列出（只列 j8 用到的）

## 许可

BSD-3-Clause，随 [j8](https://github.com/0x00-Community/j8) 一起。
