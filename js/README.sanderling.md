# The JavaScript engine

This is our version of [j8](https://github.com/0x00-Community/j8) (BSD-3-Clause), a JavaScript engine in Rust. We changed much of it: how it keeps and collects objects, how it calls functions and finds properties, and the compilers that turn busy functions into machine code (`crates/j8cranelift`), for WebAssembly too. j8's own tests and samples are left out. `servo/mozjs` takes the place of the crate `mozjs`, so that Servo uses this engine instead of SpiderMonkey.

The developer tools can take samples of the running functions, about one every millisecond (`servo/mozjs/src/engine/sampling.rs`, with `crates/j8executor/src/sampling.rs`). A second thread asks for an interrupt, and the page's thread notes its stack at the next safe point, where it would also hear that it has to stop. Unlike j8's own profiler this keeps no function from its machine code. While nobody records, there is no such thread, and only an interrupt looks at a flag.

It has a debugger (`crates/j8executor/src/debug.rs`, and `servo/mozjs/src/engine/debug.rs` for Servo): breakpoints, steps, pauses at exceptions, and the scopes and values of a script that stands still. A runtime has it only if it was made with one, so all others are as fast as before. Nothing is collected while a script stands still.

The browser's tests run it: `cargo test --release` in the folder above.
