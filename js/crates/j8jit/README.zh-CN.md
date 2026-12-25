# j8jit

[English](README.md) · **简体中文**

[j8](https://github.com/0x00-Community/j8) 的 JIT（x86-64 Unix 和 Windows、AArch64 Linux）。负责字节码 ⇒ 机器码与 JIT 调度本身：实现执行器的 `Tier`，
热函数与热循环先建成推测式 SSA 图（`j8graph`、`j8ir`），再经 mliruno 编成机器码，装进可执行内存，代替解释执行。

```text
j8bytecode ─ j8graph ─▶ 图 ─ j8codegen：llvm.func、mliruno ─▶ 机器码（x86-64、AArch64）
```

[mliruno](https://crates.io/crates/mliruno) 整个函数一起编，寄存器也由它分配。没有别的代码生成器：编不了的图留给解释器。

```text
调用 / 迭代没到阈值      ⇒ 计数，照常解释
到阈值                   ⇒ 编译（失败记下，不再重试）
进帧                     ⇒ 在本帧的寄存器上跑机器码
循环回跳                 ⇒ 在该循环头切进机器码（OSR）
停在某条指令之前         ⇒ 解释器从那里接着跑
```

## 用法

```rust
use std::rc::Rc;
let executor = j8executor::Executor::default().with_tier(Rc::new(j8jit::Jit::default()));
```

`Jit::from(n)` 设调用阈值（缺省 `Jit::THRESHOLD` = 8000；0 表示每个函数第一次调用就编）。
`dune --jit` 和 `J8_TEST262_JIT=1` 打开它。

## WebAssembly

同一个 `Jit` 也编 WebAssembly：执行器挂上它，热的 wasm 函数就跑机器码，不用另外接线（`Tier::wasm`；不经执行器时用
`WasmStore::with_tier`）。和 JS 用同一个建图器、后端、编译线程与阈值，函数被调或循环回跳满阈值后编译；热循环带着解释器的寄存器从循环头切进机器码（OSR）。标量运算、常量、分支、`br_table`、
`select`、数值全局量、线性内存读写都是机器码。调用本模块的函数时，原生栈够就直接进它的机器码，否则经解释器；`call_indirect`、
`call_ref` 和引用全局量各有回调。其余（表、GC、SIMD、抛异常）在同一组寄存器上让解释器单步执行一条。带异常处理或用
`br_on_cast` 的函数仍由解释器执行。

## 许可

BSD-3-Clause，随 [j8](https://github.com/0x00-Community/j8) 一起。
