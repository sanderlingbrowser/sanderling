# j8codegen

Machine code for [j8](https://github.com/0x00-Community/j8) (x86-64, AArch64), through [mliruno](https://crates.io/crates/mliruno), and the
executable memory it lies in. No other crate of j8 knows registers, instructions or mliruno.

`NativeBackend` compiles the graphs of `j8ir`, JavaScript's and WebAssembly's, a whole function at a time.

## License

BSD-3-Clause, as part of [j8](https://github.com/0x00-Community/j8).
