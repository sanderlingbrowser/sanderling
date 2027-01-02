# A compiler that never has to back out

*Inside Sanderling's engines, part 3 of 7. [All posts](README.md)*

Machine code for JavaScript is a bet. The compiler sees that `a + b` has always added two numbers, and writes code for numbers. One day a string comes along.

In most fast engines, optimized code then has to be abandoned in mid-function. The engine translates everything the compiled code was holding, in registers and on the stack, into the form that slower code expects, and continues there. This is called deoptimization. It is powerful, and it is one of the hardest parts of an engine to get right.

We chose a design in which there is nothing to translate.

## One frame for both

The interpreter keeps a function's variables in a row of slots in memory. We call it the window. Our machine code uses the *same* window. Whatever an instruction computes goes into its slot, exactly where the interpreter would have put it, before anything else can look there.

So whenever machine code hands over, memory looks as if the interpreter had run everything up to that point. When machine code meets something it did not expect, it asks the interpreter to do that single instruction, and usually carries on right behind it.

```mermaid
flowchart TD
  a["Machine code: is the object's shape<br>the one we have always seen?"] -->|yes| b["Load the value from its known place"]
  a -->|no| c["Interpreter does<br>this one instruction"]
  b --> d["Write the result to the window"]
  c --> d
  d --> e["Next instruction"]
```

The garbage collector, error handling and generators needed no knowledge of the compiler either. They see the frames they always saw.

The idea of sharing the interpreter's frame is not new. V8's [Sparkplug](https://v8.dev/blog/sparkplug) does it too, for the same reasons, as a quick first step before its optimizing compilers. We use it for our only compiler, and try to see how far it goes.

## What it costs

Writing every result to memory is extra work. In a sample taken while uBlock Origin compiled its filter lists, on a development build from December, 4 % of the time in machine code went to loads and stores of the window. Following pointers to objects and caches took 37 %. For code like that, memory is the problem and the window is not.

Tight loops over numbers are different, because each round waits for the memory of the last one. So a later pass, [window.rs](../../js/crates/j8cranelift/src/window.rs), keeps a loop's values in processor registers from one round to the next. It only stops reading them back. Another, [sink.rs](../../js/crates/j8cranelift/src/sink.rs), lets a write wait until something else could look at the window: a call, a return, a garbage collection. Most writes then move to paths that hardly ever run.

A third pass, [whole.rs](../../js/crates/j8cranelift/src/whole.rs), deals with a quirk of the language. All JavaScript numbers are floating point, but a loop counter is an integer in all but name. Where the bytecode proves that a value stays whole, the pass keeps it as an integer and makes a float only where somebody asks for one.

## Deciding what to compile

Compiling happens on other threads, on up to half of the processor's threads and at most eight of them. The page keeps running in the interpreter until the code is ready.

A function counts as busy after 400 calls or loop rounds. Even then we hold back. With few exceptions, nothing is compiled until functions have become busy 4,000 times in all, or one of them eight times over. Most pages are finished before a compiler could pay for itself, and while it works it competes with the page for the processor. The limit was 1,000 at first. When we lowered it to 30, pages that create thousands of elements at once took about a tenth longer. Later we raised it to 4,000, because a page as large as YouTube's has thousands of functions that are busy once and never again.

Since preview.29 some functions need no compiling at all: for websites that you open again and again, the browser [keeps machine code on disk](../persistent-machine-code.md) for the next visit.

Small functions are merged into their callers, up to 600 instructions at the first level. They work on the slots where their frame *would* be, but no frame is opened. If something unexpected happens inside, the frame is created then, with everything already in place.

When machine code keeps guessing wrong, it is compiled again with what the caches have learned since. Each new attempt needs twice as many misses as the last, so a function that never settles does not keep the compiler busy for ever.

## Cranelift does the last step

We turn bytecode into the input language of [Cranelift](https://cranelift.dev/), a compiler backend in Rust, and it produces the instructions for the processor. For JavaScript we run it with its optimizer switched *off*. The code came out just as fast, and compiling took a third less time. Our own passes know things that a general optimizer cannot, such as that the shape of an object was checked three instructions ago.

For WebAssembly the optimizer stays on. There the types are known from the start, so it has something to work with.

## Rewriting `map` in JavaScript

Built-in functions such as `map` and `sort` were written in Rust, and that made them slow. Each element meant leaving machine code, going through Rust, and entering machine code again for the callback.

So the common ones now have a twin, [written in JavaScript](../../js/crates/j8executor/src/twins.js). Our compiler treats it like any other function, so calling the callback is an ordinary call from one piece of machine code to another. A page cannot tell the two apart.

The twin for `sort` taught us to be careful. The first version did not notice when a list was already in order, or in reverse order, and called the comparison about seven times too often on reversed lists. Our tests were all green. But one news site sorts a long price table by date, and loading that page took about 30 % longer. We found that by loading the real page before the release. Now sorted, reversed and mixed lists are part of what we time.

## What did not help

A list we would have liked to find in somebody else's post. None of these gave a gain that we could measure:

- Cranelift's optimizer and its faster register allocator, for JavaScript
- telling Cranelift which memory accesses cannot overlap
- putting machine code into large memory pages
- higher limits for merging functions
- letting functions forget what they learned while the page loaded

## Where it falls short

In Octane, machine code makes our engine 3.3 times as fast as the interpreter alone. Chromium was still 7 to 8 times faster than us in JetStream 3, with development builds from late December.

Part of that gap is in this design, since V8 has optimizing compilers that go much further than ours. A large part is not in compiled code at all: built-in functions, creating objects, and the time before anything is compiled.

**Next:** [Moving objects under a running browser](04-moving-objects.md)
