# Three engines, and what is ours in them

*Inside Sanderling's engines, part 1 of 7. [All posts](README.md)*

People say "browser engine" as if it were one thing. In Sanderling it is three. One turns HTML and CSS into boxes on a page. One runs JavaScript. One draws 3D for pages that use WebGL. All three are written in Rust, and we wrote a different share of each.

This post says who made what. The rest of the series is about the parts that we made or changed.

```mermaid
flowchart LR
  net["Network<br>and ad blocker"] --> page["<b>Page engine</b><br>Servo, with our changes"]
  page <--> js["<b>JavaScript engine</b><br>grown from j8"]
  js --> gl["<b>WebGL</b><br>ours, on wgpu"]
  page --> paint["Painter<br>WebRender"]
  gl --> paint
  paint --> screen(["Your screen"])
```

## The page engine is Servo

[Servo](https://servo.org/) reads the HTML, works out the styles, lays out the boxes and holds the page's elements for scripts to change. It is the work of the Servo project, over more than a decade, and Sanderling would not exist without it.

We use version 0.9 with changes to about two dozen of its crates. [engine/README.md](../../engine/README.md) lists them all. Some fill gaps in web standards, such as `:has()` and container queries. Others make pages feel quicker, and part 6 is about those. Servo does not accept contributions made with AI tools, and ours were, so the changes stay with us.

## The JavaScript engine grew from j8

Servo normally runs JavaScript with SpiderMonkey, the engine from Firefox. It is excellent, and it is written in C++. We wanted a browser with no C or C++ compiled into it, so it had to go.

We started from [j8](https://github.com/0x00-Community/j8), an open source engine in Rust whose authors laid it out like Chrome's V8. From j8 we have the instruction set, the interpreter's structure and much of the standard library. It also brought its garbage collector, [paragc](https://crates.io/crates/paragc), and the parser from the [oxc](https://oxc.rs/) project.

Then we changed a great deal of it:

- how large scripts are read, on several processor cores at once ([part 2](02-from-text-to-running-code.md))
- how busy functions become machine code, with [Cranelift](https://cranelift.dev/) doing the last step ([part 3](03-a-compiler-that-never-backs-out.md))
- how memory is cleaned up while Servo holds on to the same objects ([part 4](04-moving-objects.md))

To Servo, all this looks like SpiderMonkey. Our crate `mozjs` in [js/servo/mozjs](../../js/servo/mozjs) offers the functions that Servo calls there, and answers them with our engine.

## WebGL is ours, on top of wgpu

WebGL gives a page nearly direct access to the graphics card, by the rules of OpenGL ES. Browsers usually pass those calls to a system driver by way of ANGLE, a C++ library.

Ours does what OpenGL ES 3.0 does with [wgpu](https://wgpu.rs/), which speaks Vulkan on Windows and Linux and Metal on the Mac. The shader checker, the shader translator and the bookkeeping for OpenGL's rules are our own. The hard work of talking to three graphics systems is wgpu's. Part 5 tells that story.

## What "100% Rust" means here

No C or C++ code is compiled into the browser. A script, [packaging/rust_only.py](../../packaging/rust_only.py), checks that.

It does not mean that nothing else ever runs. Like every Rust program, Sanderling uses the system's own libraries, such as graphics drivers and video decoders. On Windows, a small part of Microsoft's C runtime is linked in. The encryption has proven assembly inside its Rust files. And there is plenty of `unsafe` Rust, because garbage collectors and compilers cannot do without it.

Rust did not make the browser faster by itself either. When we replaced the last C and C++ parts, speed stayed the same.

## Where that leaves us

Behind Chromium, by a good distance. In Speedometer 3.1, on one Windows PC, preview.11 scored 7.8 and Brave 26. Chromium's engines have had many years of tuning by large teams.

Against [Boa](https://github.com/boa-dev/boa), another JavaScript engine in Rust, ours was 12.8 times faster in the old Octane benchmark, in a development build of late December. Boa has no machine code, and needs about a fifth of our memory there. The details are in our [benchmarks](../../README.md#benchmarks).

So this is not a series about how we won. It is about how the pieces work, and what we learned while building them.

**Next:** [From text to running code](02-from-text-to-running-code.md)
