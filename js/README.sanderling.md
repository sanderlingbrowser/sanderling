# The JavaScript engine

This is our version of [j8](https://github.com/0x00-Community/j8) (BSD-3-Clause), a JavaScript engine in Rust. We changed much of it: how it keeps and collects objects, how it calls functions and finds properties, and the compilers that turn busy functions into machine code (`crates/j8cranelift`), for WebAssembly too. j8's own tests and samples are left out. `servo/mozjs` takes the place of the crate `mozjs`, so that Servo uses this engine instead of SpiderMonkey.

The browser's tests run it: `cargo test --release` in the folder above.
