# JavaScript front end: from text to bytecode

Our engine began as [j8](https://github.com/0x00-Community/j8), an open source JavaScript engine in Rust. This page covers what happens between a script arriving from the network and its first instruction running. Machine code comes later, in [the compiler](JavaScript-Compiler.md). For a shorter telling of the same, there is [a post on the blog](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/blog/02-from-text-to-running-code.md).

The one fact that shapes this whole part is that most of the JavaScript on the web never runs. A news site or a single page app ships megabytes of bundled code and calls a small share of the functions while it loads. An engine that does honest work for every function is slow for no benefit, and an engine that skips work has to be able to do it later without the page noticing.

## The path of a script

```mermaid
flowchart LR
  text["Script text"] --> scan["Scan for nesting"]
  scan --> pieces["Pieces, parsed on up to 3 helper threads"]
  scan --> main["Parser of the whole program"]
  pieces --> main
  main --> scope["Scope analysis for everything"]
  scope --> code["Bytecode for what runs at once"]
  scope --> stubs["Stubs for all other functions"]
  stubs -- "first call" --> late["Bytecode for one function"]
  code --> interp["Interpreter"]
  late --> interp
```

The parser is [oxc](https://oxc.rs/), in a copy of ours with a few additions, kept in [js/vendor/oxc_parser](https://github.com/sanderlingbrowser/sanderling/tree/main/js/vendor/oxc_parser). Everything after the syntax tree is in [js/crates/j8compiler](https://github.com/sanderlingbrowser/sanderling/tree/main/js/crates/j8compiler).

## Parsing in pieces

Parsing JavaScript on several cores sounds impossible at first. Whether a `/` starts a regular expression or divides depends on what came before it, and `await` or `yield` mean different things in different functions. You can't cut a file in the middle and hand out the halves.

What we do instead is guess, in a way that can't be wrong. A quick scan over the text tracks brackets, strings, templates and comments, and notes places where a statement seems to begin. It cuts the text there into pieces of 16 to 64 KiB. Other threads parse those pieces while the scan is still going on. Meanwhile the ordinary parser works through the program from the start. Whenever it is about to parse a statement, it asks whether a piece starts at exactly this position and was parsed in the same grammar context. If so it takes the finished statements and jumps behind them. If not, it parses the statement itself.

The scan can therefore be wrong without any harm. A piece that isn't really a statement is one that the parser never arrives at, so nobody ever asks for it. The resulting tree is always the one that a single thread would have made. That property is why we allow ourselves a scan that doesn't understand JavaScript fully, and it is the reason to prefer this design over one with a "correct" splitter that would have to be proven.

Deciding *where* to cut is less trivial than it sounds. Until preview.25 the scan only cut between statements of the program and of function bodies, not inside blocks. The scripts of one very large company consist of huge functions whose whole content stands in `try { … } catch { … }`, so for the scan they were one statement, and one thread did everything. Now a block inside a function may be cut too ([nesting.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8compiler/src/nesting.rs)), with two exceptions that it has to recognize: the body of a `switch`, which holds cases and not statements, and whatever follows `try`, `catch`, `else` or the condition of an `if`, since that belongs to a statement that has begun. If it gets one of these wrong, the piece is wasted and nothing else happens.

The limits are in [pieces.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8compiler/src/js/pieces.rs):

- Only texts from 96 KiB on are split. Below that, starting threads costs more than it saves.
- There are at most three helper threads, because the passes that follow keep other cores busy.
- A piece that nests more than 1,000 levels is left to the main parser, which runs on the thread with the large stack.

For tests there is a build feature, `check-twice`, which lowers the limit to 256 bytes and the piece size to 64, so that ordinary test programs go through this path all the time. Whenever a fast path only starts above some size, we want a build in which it starts at once. Otherwise the test suite, which consists of tiny files, never sees it.

## Lazy functions

The first pass checks the whole script for early errors and resolves every name, but writes bytecode only for code that runs immediately. Any other function becomes a stub of at most 64 bytes ([lazy.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8compiler/src/js/lazy.rs) asserts the size at compile time) holding its place in the text and the scopes around it.

Why resolve all names, and not just check syntax the way a preparser does? Because a function's inner functions decide how its own variables are stored. If a closure captures `x`, then `x` lives in a heap context and not in a register. V8's preparser has to work this out too, and doing it once, for everything, is simpler and lets later compilation trust the answers. Everything that the resolver found is keyed by source position, so it still applies when a function is parsed a second time.

The syntax tree is a trade of memory against time. It is many times larger than the text, but the functions that a script needs are mostly called during its first run. So the tree stays in memory while the script runs for the first time, and is dropped after that. A function called later is parsed again on its own. The trees of the last few functions parsed this way are kept for a while, within limits of 2 and 4 MiB, because calls after the start come in clusters: one click handler calls ten functions of the same module.

Two consequences are worth knowing when you work here:

- Compilation of a single function has to produce exactly what compiling the whole file would have produced. The feature `forget-trees` sets the limits to zero, so that each late function really is parsed again, and test262 is run in that mode too.
- `Function.prototype.toString`, error positions and stack traces need the text, so the text is what an idle script costs. Text that is pure Latin-1 is kept at one byte per character.

## Off the main thread

In Servo, as we found it, classic scripts were compiled on the thread that also runs the page. We moved this in steps:

- Classic scripts of 32 KiB and more compile on a thread ([module_compiler.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/scripting/module_compiler.rs)). At that size compilation takes about 5 ms, and handing it over lets the page do other work in between. For shorter ones the detour costs more than it saves.
- Modules compile on up to four threads. A page with several hundred small modules, which is common for development builds and some large sites, benefits the most. A module below 4 KiB is compiled on the spot.
- Scripts of extensions are compiled once per process and shared by all frames. A content script that goes into every advertising frame would otherwise be compiled thirty times on one page.

A compiled script that can cross threads is what SpiderMonkey calls a stencil, and since Servo is written against that interface, ours has the same shape ([stencil.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/servo/mozjs/src/engine/stencil.rs)). There is also a cache of compiled scripts for the next page of the same site ([scripts.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/servo/mozjs/src/engine/scripts.rs)). It is separate for each runtime, and a runtime only ever holds pages of one site. If it were shared further, a page could find out by timing whether you had visited some other site that loads the same script.

## The instruction set

The bytecode is a register machine with 64-bit instruction words, defined in one place, [isa.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8bytecode/src/isa.rs), by a macro that also generates the decoder, the disassembler and the operand checks. Three choices in it have paid off.

**Registers, and no accumulator.** V8's Ignition uses an accumulator to make bytecode small. We pay 8 bytes per instruction and get code that a compiler can read without reconstructing where values went. Since most functions are never compiled to bytecode at all, density matters less than it did when everything was compiled.

**One instruction set for JavaScript and WebAssembly.** `Add` adds two JavaScript values, `Add32` two 32-bit integers, `FAdd` two floats. A WebAssembly function is turned into the same instructions, interpreted by the same loop, and compiled by the same backend. That saved us a second interpreter. The disadvantage is that each design choice has to suit both.

**Calls use a window, as in Lua.** The caller puts the function, the receiver and the arguments into its topmost registers, and the callee's frame simply begins there. No arguments are copied. The [compiler](JavaScript-Compiler.md) builds on this heavily.

The code generator is driven by destinations: `expr(e, dst)` leaves the value of `e` in register `dst`, and `effect(e)` evaluates it for its effects only. There is no separate optimizer on bytecode. Small patterns are recognized while generating, such as a `for`-`of` over an array literal, which uses plain registers and never makes the array.

## Shapes and inline caches

An object's property names and their order form its shape, which objects made alike share. An instruction that reads `o.x` remembers the last shape it saw and where `x` was, and the next time it only compares shapes. That is textbook. What we changed was mostly driven by looking at real pages:

- **Prototype chains up to six steps** ([ic.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/ic.rs)). `addEventListener` is on the fifth object up from an element. A cache that only looks one or two steps up, which is enough for benchmarks, misses constantly on DOM code.
- **"Not there" is cached as well.** Libraries ask for properties that don't exist all the time (`if (x.then)`, `options.foo || default`), and walking a whole prototype chain to find nothing is the most expensive kind of lookup.
- **Getters are cached as calls**, because in a browser most properties of DOM objects are getters.
- **Beyond a few shapes per place**, a second table for the whole page takes over ([lookups.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/lookups.rs)). A framework's inner loop that sees hundreds of shapes would otherwise fall back to a hash lookup each time.

Shapes are also what the machine code compiler reads. It has no type analysis of its own to speak of. It looks at what the caches have seen.

### Objects with thousands of names

Shapes have a limit. An object that gets a new shape for each of its 5,000 properties would leave a long trail of shapes that nobody else uses. So a large object, or one from which properties are deleted, keeps its names in a table of its own, a *dictionary*. It has no shape, and an inline cache has nothing to compare. For a long time that was fine, since we believed that such objects are used as maps, with a different name each time.

One company's compiler for JavaScript does something else. It puts *all functions of an application* into a single object named `_`, thousands of them, and every call in the program is `_.ab(…)`. In its mail client, each of those calls was a search by text.

Since preview.25 a dictionary has a stamp ([shape.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8framework/src/storage/shape.rs)). It is a number that no other dictionary has ever had, and it stays the same for as long as each property stays in its place. Adding a property doesn't change it, because the others don't move. Deleting one does. A table for the page remembers "under this stamp, this name is at place 1,204" ([lookups.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/lookups.rs)). Nothing in there has to be cleared after a garbage collection, as a stamp never comes back. Compiled code goes one step further and keeps the address of the slot itself, until the dictionary announces that its slots are about to move.

Dictionaries of up to 1,024 names that are read more often than they have names get a shape again, because then the ordinary caches are better.

A related table ([scopes.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/scopes.rs)) does the same for variables that have to be searched by name, as in functions with a sloppy `eval`. There the shapes of the scopes on the way serve as the stamp.

## Quadratic traps

A fair number of our worst slowdowns weren't missing optimizations but operations whose cost grew with the square of their input. Deleting 30,000 properties from a large object took 3 seconds and now takes 7 ms. Unions and intersections of sets had the same fault, as did `codePointAt` on some texts. `localeCompare`, called by a page that sorted a list of prices, set up its language rules anew for every single comparison.

No profile of ordinary pages shows these, because ordinary inputs are small. So there is now a script that runs each built-in with n and with 10n elements and complains about anything that grows faster than it should. It is dull, it takes a minute, and it has found more than several days of profiling did. A few cases are known and left: `slice(1)` repeated through a text full of emoji, objects with thousands of symbol keys, and prepending to a very long text.

## What is left

- **Compiling at the start.** Even with everything above, the first run of a large library takes 1.3 to 3.6 times as long as in Node, depending on the library. Parsing is roughly level. The difference is in running code for the first time, see [where the time goes](JavaScript-Performance.md).
- **Default parameter values** see variables of the function body in one corner case where the standard says they should not.
- **Functions cost memory.** Each function object is 112 bytes plus a second cell. Most pages have tens of thousands of functions that never run.
- **Many globals in one script.** A script that declares 10,000 global names copies a growing table for each, and needs hundreds of megabytes for a moment. The table should be built once.
