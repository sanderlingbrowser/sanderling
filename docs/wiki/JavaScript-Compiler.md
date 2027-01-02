# The machine code compiler

Functions that run often are compiled to machine code. The compiler lives in [js/crates/j8cranelift](https://github.com/sanderlingbrowser/sanderling/tree/main/js/crates/j8cranelift/src) and the rules for when it is used in [machine.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/machine.rs). It has one tier, it never deoptimizes in the usual sense, and it is built on [Cranelift](https://cranelift.dev/), the code generator of Wasmtime. For a shorter telling, there is [a post on the blog](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/blog/03-a-compiler-that-never-backs-out.md).

## The constraint that came first

The usual design of a fast JavaScript engine has three or four tiers. V8 has an interpreter, a baseline compiler without optimization, a middle tier and an optimizing one. Each step makes better code and costs more to produce. The top tiers keep values unboxed in machine registers, inline aggressively, and when an assumption fails they rebuild an interpreter frame from a side table and continue there. That last part, deoptimization, is where a remarkable share of the serious faults in browser engines has come from.

We had weeks, not years, and nobody to review the result. So the first question wasn't which optimizations we want, but which design would be hard to get wrong. The answer was to give up something at the start: machine code uses the interpreter's own frame.

## One frame for both

Every JavaScript function has a window of registers in memory, which the interpreter reads and writes. Machine code gets the same window. When it computes a value, it writes that to its register in the window. When it needs one, it reads it from there, or uses a copy that it still has in a processor register.

This gives a property that everything else rests on. At the boundary of any instruction, the state of the function is in the window, complete and in the form the interpreter expects. So:

- **There is nothing to translate when a guess fails.** The machine code tests the shape or type it was made for. When the test fails, it asks the interpreter to carry out that one instruction, notes that it missed, and carries on behind it. A function never "falls out" of machine code for good because of one odd value.
- **The garbage collector doesn't need stack maps for compiled code.** It walks the windows, as it did before there was a compiler.
- **Exceptions, generators and the debugger** see ordinary frames.
- **Switching is possible in both directions at any marked instruction.** A long loop can move into machine code in the middle, and out again.

The price is memory traffic. A naive version of this writes every intermediate result to memory, and each round of a loop waits for the store of the last. Four passes win most of that back, all of them after the fact and each of them optional:

| Pass | What it does |
|---|---|
| [window.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/window.rs) | Keeps the registers of a loop in processor registers where paths join, so that a loop variable doesn't travel through memory |
| [whole.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/whole.rs) | Keeps counters as integers from round to round. To a script all numbers are floats, and converting back and forth to index an array was a large share of simple loops |
| [sink.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/sink.rs) | Delays writes to the window until something could look at them: a call, a return, a collection. Most writes then move to paths that hardly ever run |
| [tidy.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/tidy.rs) | Drops computations repeated within a few instructions, such as taking an object's address out of its tagged value |

Each of these can be switched off, and random programs are run with and without them and compared. It would have been more elegant to design an intermediate representation in which all this falls out by itself. We chose passes that can only make a correct program faster, over one representation that has to be right about everything.

## Why Cranelift

j8 came with a compiler of its own for x86-64. We don't use it, for two reasons. We need Apple silicon as well, and a code generator is the part where an unnoticed mistake is worst. Cranelift is written in Rust, supports both architectures, is used in production to isolate untrusted WebAssembly, and has been fuzzed for years.

It has costs. It is made for WebAssembly, where compile time is a side concern, and for a busy JavaScript function it takes 20 to 39 ms, of which register allocation is about 45 %. It knows nothing about JavaScript, so everything about types has to be in the code that we feed it. And at our setting it doesn't turn a division by a constant into a multiplication, which we noticed only because `x % 5` was slow.

Cranelift's own optimizer is switched off for JavaScript and on for WebAssembly. For JavaScript it made no measurable difference in the speed of the code, since our own passes had already done what it could have found, and compile time did matter.

We keep a copy of its register allocator, [regalloc2](https://github.com/sanderlingbrowser/sanderling/tree/main/js/vendor/regalloc2). A single loop in it took half of the compile time of large WebAssembly modules, because its cost grew with the square of something that is small in ordinary functions and huge in the output of a Kotlin or .NET compiler.

## When to compile

The thresholds in this section look arbitrary. They aren't, and they are the part most worth reading before you change anything here, because we changed them and had to change them back.

A function counts its calls and the rounds of its loops. After 400 it is *busy*. But a busy function isn't compiled yet. The page has a budget called patience: the first 1,000 busy events only use that up ([lib.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/lib.rs)). A single function that has been busy eight times is compiled regardless, since otherwise one long loop would spend everybody's patience in the interpreter.

The reasoning is that most pages run their scripts for a moment and are done. Compiling takes time on other cores, warms up nothing that will be used again, and competes with the page itself for the processor and for memory bandwidth. Only a page that keeps running scripts earns a compiler.

In a test shell, lowering the patience from 1,000 to 30 looked like an obvious gain. A page build of a large news site became 15 % faster. In the browser, over 40 recorded pages, scripts took 4,357 ms instead of 3,833, so it was more than 10 % worse. A value of 300 was no better. The change had been handed over for a release and was taken out again. Since then, a change to *when* we compile has to show its gain in the real browser on many short pages. A single busy page isn't evidence, and neither is a shell.

Further rules, all found by measuring:

- **The first version of a function is simple.** Nothing is merged into it, because while a page loads hundreds of functions are waiting and most won't run for long. That takes a third of the time and makes a third of the code. A sampler then finds functions that are still running later and has them compiled again, with everything.
- **Short functions go first in the queue**, but waiting counts: each 32 ms of waiting makes up for one instruction. So nothing waits forever.
- **Up to half of the processor's threads compile, and at most eight.** They end after half a second without work, since Cranelift leaves megabytes of scratch memory with each.
- **Compiling again takes twice as many misses each time.** A function whose types keep changing settles into its last version, and doesn't occupy a thread forever.
- **Functions of more than 8,000 instructions stay in the interpreter.** They are nearly always the outermost code of a bundle, which runs once.
- **Machine code that no longer runs is dropped at a collection**, but only after it has been idle for eight of them. Collections can follow each other within a single frame of an animation, and forgetting a game's functions between frames was as bad as it sounds.

### Moving calls to newer code

Compiled code calls other compiled functions directly, by an address in a small record at the place of the call. When a function gets newer code, those records have to be found. The first version forgot *all* of them, each time. While a large app loads, hundreds of functions are renewed within seconds, and thousands of calls had to find their way again after every one.

Older code isn't wrong, though. It is only slower. So since preview.25 calls go on to the old code for a while, and the functions with newer code are collected in a list ([machine.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/machine.rs), `renew` and `lead_on`). The records are gone through once for the whole list: when it is long enough that each function on it pays for about a thousand records, or at the latest after compiled code has been entered 1,024 times.

## Merging calls

Small functions are merged into their callers, up to 64 of them, where one may have at most 100 instructions, or 20 if it is called rarely. Getters are merged as well. The limits for what counts as small are generous to tiny functions, which cost hardly more than the call.

A merged function still has its window: it is the caller's topmost registers, where its frame would have begun anyway. So if something inside it goes wrong, the interpreter can be given real frames for every level. This too follows from the shared frame, and without it, inlining would have needed the full machinery of deoptimization.

## Twins: built-ins written in JavaScript

`array.map(f)` is a native function that calls back into JavaScript for each element. Every one of these calls had to set up an entry into machine code, and that cost more than most callbacks do.

So a few built-ins, among them `map`, `filter`, `forEach`, `reduce`, `find` and `sort`, have a twin in JavaScript ([twins.js](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8executor/src/twins.js)). When compiled code calls the native function in the ordinary way, it goes to the twin, which is itself compiled and into which the callback can be merged. A page can't tell: twins don't show up in stack traces and nothing hands them out.

They were also a lesson. The first version of the `sort` twin was a plain merge sort. On one news site a page suddenly took 30 % longer to load. The site sorted prices by date, newest first, and they came sorted oldest first. The native function notices when a list is already in order or reversed. Our twin didn't, and called the comparison about seven times as often. If you replace something with a faster version, check that it isn't faster only on random data.

There was a second one: for a while calls went to the twin even when the callback was cold. Interpreting a twin that interprets a callback is about twice as slow as the native loop, and the same page got 14 % slower. The twins are now only used from machine code that has reason to.

## WebAssembly

WebAssembly goes through the same crate and shares the workers, but it is the easy case. Types are known, so there is nothing to guess and nothing to miss. Registers live in Cranelift variables and not in a window ([translate.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/translate.rs)). Rare instructions are handed back to the interpreter one at a time, which made it possible to ship vector instructions, garbage collected structs and exceptions step by step, each correct from the first day and fast later.

What is slow is the border. Calls between JavaScript and WebAssembly are far more expensive than in Chromium, where they were optimized for years. One JetStream test that does little else is 48 times slower than in Chromium, our worst result anywhere. In real 3D pages it matters less, because they make thousands of such calls per frame and not millions.

## Memory for code

Code is written to fresh pages which are then made executable and never writable again ([executable.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/executable.rs)). Finished functions wait up to 5 ms or 64 KiB for each other and share pages, because on Windows such regions start 64 KiB apart, and code spread out like this also competes for the same few places in the processor's caches.

On a Mac such memory has to be asked for in a special way, and a test machine may not tell you if it isn't. [That story](Build-and-Releases.md#test-machines-that-allow-too-much) is told elsewhere.

The code contains no addresses. Whatever belongs to the function is reached through a context. This was a safety choice, since the collector moves objects, but it made something else possible: machine code can be stored and used by another process.

## Code that outlives its process

When you go from one page of a site to the next, Sanderling often starts a new process for it. The browser now hands the site's machine code to the next process, in memory only ([kept.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/kept.rs), [code_store.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/code_store.rs)). A React page opened again in a new process was ready after 266 ms instead of 291.

### On disk

The more ambitious version keeps a site's machine code on disk for the next day. It was an experiment for a few days, and since preview.29 it is on, for websites that use `https`. Extensions get none. [docs/persistent-machine-code.md](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/persistent-machine-code.md) is the full design.

**What it brings** is less work and not more speed. On 100 local test sites, the browser used 19 % less processor time by the fourth start. The first visit only notes a script, the second compiles code that can be kept, which costs 10 % *more*, and the third is the first that saves. The typical page isn't ready sooner. Three of four real sites compile so little that we couldn't see a clear saving. So it is for the sites that you open every day, and we have never measured what it does for a battery.

**What makes it delicate** is that whoever can write to such a file can have code run. The hash of a function's bytecode finds the *right* function, and proves nothing about the machine code beside it. What counts is who brought the bytes:

- Only the browser's process touches the files. They are sealed with a key of this profile, and a file that was changed, cut or moved doesn't open. Then the page compiles as always.
- The [gateway](Processes-and-Sandbox.md#the-guard-at-the-door) decides from its own records which site a page's process may give code for, and that is also the only one whose code it gets.
- The seal doesn't show that the process was honest when it handed the code over. So code has an end: two weeks after its line began, however often it was used or stored again meanwhile, it is gone, and everything is compiled anew.
- After a crash of a process with kept code, that site's code is deleted.

**What it says about you.** A folder with a file for each site would be a second history. So names are keyed hashes, the index is sealed, private windows write nothing, and everything goes when you clear your history. There is a switch in the settings.

## How we test it

- **Random programs**, generated to contain getters, proxies and odd prototypes behind *every* read, and compared between Node, our interpreter, and our compiler in several settings. The generator has to be mean on purpose. One that only varies the part you changed won't find that you broke its neighbour.
- **test262 with everything compiled before its first call**, and once more after two calls. An ordinary run never reaches the compiler, because the tests are too short.
- **Very small thresholds for collection**, in release builds. Debug builds have hidden faults that only a release build showed.
- **Checked builds**, which verify the facts that the passes rely on while running.

## What we tried and dropped

| Idea | Result |
|---|---|
| Cranelift's higher optimization level for JavaScript | No faster code |
| Cranelift's single pass register allocator | Compiles faster, but the code loses more than that |
| Telling Cranelift which memory can't overlap | No difference |
| Machine code in 2 MiB pages | No difference |
| Merging larger functions | No gain, more code |
| Removing repeated checks by value numbering | No gain beyond what `tidy.rs` does |
| Constants from a shared table | 4 to 5 % slower |
| Fetching the functions of a loop's nodes early | 2 to 23 % slower |
| Learning types anew once a page has loaded | No gain |
| A quick first tier without Cranelift | Estimated only. See below |

## The open question: a first tier

When a page starts, our finished machine code is good, but it arrives late. In a test that builds a React page again and again, the interpreter alone takes 200 to 240 ms a round. With the compiler working in the background, the rounds take 147, 149, 111 and 128 ms, and only later 51. Node is at 66 and 55 with its quick compiler, then 48, 36, 24.

What is missing is what V8 calls Sparkplug: a compiler that turns bytecode into machine code almost instruction by instruction, in microseconds. We estimated what it would give, about a quarter of the start at best, and set against it a second code generator that has to be correct on two architectures. We decided against it then. That estimate assumed that compiling sooner with Cranelift would give most of the same gain, and as told above, it didn't. So the question is open again, and it is the first thing we would look at if work on the engine's speed goes on.
