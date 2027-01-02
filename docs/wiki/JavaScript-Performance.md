# JavaScript performance: where the time goes

This page collects what we know about how fast the engine is, what it spends its time on, and what is worth doing next. All numbers are our own, from single machines, and nobody has reviewed them. [How we measure](Measuring.md) explains why so many first impressions turned out to be wrong.

## Where we stand

| Test | Ours | Compared with |
|---|---|---|
| Speedometer 3.1, one Windows PC, preview.28 | 11.6 | Brave: 26 |
| JetStream 3, one cloud machine, development builds | 17 to 22 | Chromium: 142 to 170 |
| Octane, one cloud machine | 8,696 | Boa 0.22: 678 |

So a Chromium browser is still a bit more than twice as fast on a test of whole web apps, and seven to eight times on a test of pure computation. The first number is the one that people feel.

On 28 December 2026, an early preview got 6.3 in Speedometer on the same PC. On 1 January 2027, preview.28 got 11.6, about 1.8 times as much. No single change did that, [as the next section explains](#speedometer-is-flat). Some were in the engine, such as [freed memory](Garbage-Collection-and-Heap.md#freed-memory), some in the build, and some [in layout and drawing](#speed-that-isnt-in-the-engine).

Our 11.6 is the median of three runs (11.4, 11.6 and 11.6), without ad blocking and without extensions. The 6.3 and Brave's 26 are single runs from 28 December, also without ad blocking. By [our own rules](Measuring.md), a single run is enough for a direction and not for the digit after the point.

## Speedometer is flat

Speedometer runs twenty small web apps. In a preview of late December, averaged with the weights that the score uses, the page's thread spent its time like this:

| Share | On what |
|---|---|
| 38 % | JavaScript: 13 interpreting, 11 in machine code, 8 in its helpers, 6 in built-ins |
| 33 % | Styles and layout |
| 21 % | Functions of the DOM |
| 2 % | Garbage collection |

The largest single function takes 1 %. That is the most important fact here. There is no hot spot left. If compiled code were twice as fast tomorrow, the score would rise by about 6 %. Making one of the twenty apps 12 % faster gives 0.6 %.

So a change only shows if it touches a cost that all parts share. The ones that did:

| Change | Gain |
|---|---|
| Building with a [record of what runs often](Build-and-Releases.md#a-record-of-what-runs-often) | about 10 % |
| Keeping up to 32 MB of [freed memory](Garbage-Collection-and-Heap.md#freed-memory) for a second | about 7 % |
| Collecting garbage [while idle](Garbage-Collection-and-Heap.md#collecting-while-idle) | removed most of 7 %, the share of collections before it |
| Drawing groups in SVG without scaling each layer like a photo | one chart test took half the time |

By part, the distance to Chromium at that time ran from 1.8 times for a canvas chart library to between 5 and 6 times for the older frameworks such as jQuery and Backbone. The canvas test is close because most of it is drawing.

## The start of a page

Speedometer's apps run long enough to be compiled. Real pages mostly don't. When they do run into the engine's limits, it is right at the start, where all code is cold:

- For eleven popular libraries, the first run takes 1.3 to 3.6 times as long as in Node. Once warm, it is 2.6 to 10 times.
- Parsing is level with Node. The time goes into interpreting functions that are called a few times each.
- Machine code comes late, see [the open question of a first tier](JavaScript-Compiler.md#the-open-question-a-first-tier).

In real pages that is less dramatic than it sounds. Over our 40 recorded pages, scripts take about 45 ms each, of about 150 ms until the page has loaded.

## Large differences that remain

| What | Compared with Chromium or Node |
|---|---|
| Many small calls between JavaScript and WebAssembly | 48 times slower, in one JetStream test |
| `async` functions and promises in a tight loop | 26 to 45 times in JetStream. Three calls with waits: 1.35 µs against 0.13 |
| `split`, sorting with a function, rest parameters | up to 8 times |
| Creating a `Date` from parts, a new `Proxy`, `defineProperty` | several times |
| Setting up an `Intl` formatter | several microseconds each, which hurts if a page makes one per call |

The cause of the second one is instructive. An `async` function in our engine used to be a promise, a generator and a state object, with three trips through the queue of microtasks. Taking away one object gave nothing. Shortening the *path*, so that machine code starts, suspends and finishes such a function directly and jobs of one page run together, gave 30 %. What remains is copying the state out of the frame at each wait and back into it.

## Speed that isn't in the engine

In preview.27, Speedometer 3.1 was about 10 % faster than in preview.25 on our Linux machine, and about level on GitHub's Windows machines. Not much of that is about running JavaScript as such. Layout, styles and drawings in pages take less time, and much of it comes from [pull request 20](https://github.com/sanderlingbrowser/sanderling/pull/20). Some of the ideas in this version, which work elsewhere too:

- **Don't do layout for a question about style.** `getComputedStyle` used to bring everything up to date. If the property doesn't depend on sizes, styles are enough.
- **Threads only when there is work for them.** Stylo went to its pool for every change. Now it starts on the thread that asks and spreads out once a level of the tree has enough elements.
- **Don't parse a drawing twice.** Icons that are equal share one parsed tree and one picture. A test page with 1,200 small drawings opens in less than half the time on a real Windows PC.
- **No copies on the way to the painter.** A display list travels in the message itself and not through two channels made for each frame.

preview.29 added about 5 % more in Speedometer over preview.28, on GitHub's Windows machines. We haven't measured it on the PC from the top of this page.

preview.30 brought another 1 to 3 % on the same kind of machine. What changed is mostly about waiting for memory, and about text:

- **Asking for memory before it is needed.** Our allocator keeps free blocks in a list, and each one holds the address of the next. Reading it meant waiting for main memory, since such a block was often freed long ago. That was the most expensive single instruction in the whole browser. Now the processor is told to fetch the next block [while the current one is given out](https://github.com/sanderlingbrowser/sanderling/blob/main/memory/src/page.rs). The collector does [the same for dead objects](https://github.com/sanderlingbrowser/sanderling/blob/main/js/vendor/paragc/src/sweep.rs) whose native part has to be freed, four and eight objects ahead.
- **Text that isn't English.** Our engine keeps strings in UTF-8, and those with other letters than ASCII in UTF-16 as well, since JavaScript counts in that. Counting and converting went letter by letter, and now [goes many bytes at a time](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8framework/src/values/text.rs).
- **Compare only what can differ.** With `transition: all`, every property of an element was compared after each change. But two styles of an element share most of their parts, and a part that is shared [needs no look](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/stylo/properties/helpers/animated_properties.mako.rs).
- **The simplest letters first.** When text is laid out, each letter needs a font and a script, which decides where a piece of text ends. Most letters are ASCII and [go on with the piece before them](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/flow/inline/text_run.rs). Asking only that saves the rest. It also counts no references to the font, over which several threads had been waiting for each other.

preview.31 is level with it. In preview.32, pages that write their lists anew with each change, such as to-do apps, are up to 17 % faster on Linux.

Fetching early isn't a recipe. We tried it for the functions in a loop too, and it [made things slower](JavaScript-Compiler.md#what-we-tried-and-dropped).

## What a mail client taught us

Large web apps are where people feel our speed the most. On one PC, Gmail took about 55 seconds after opening until it was quiet. With preview.25 it is about 32, a mail opens in 0.27 seconds and not in 0.39, and a list that wasn't open before comes in 1.3 and not in 2.3. These are clock times from two runs each. It is still slower than in Chrome.

Both changes behind this are about scale, and neither would show in a benchmark:

- [Objects with thousands of names](JavaScript-Front-End.md#objects-with-thousands-of-names) have remembered places now.
- [Calls move to newer code together](JavaScript-Compiler.md#moving-calls-to-newer-code), and not one function at a time.

What remains is flat: no single function of the app or of the engine stands out any more. The obvious knobs did nothing in four runs each: compiling earlier (twice as much compiling, and if anything slower), collecting garbage half as often (only more memory), and other cores for the threads that compile.

## What a 3D game taught us

Our hardest test is a 3D city that you ride through, with three.js, 800,000 live objects and thousands of matrix computations a frame. When our engine first ran it, on one PC, it reached 28 frames a second, where the same browser with SpiderMonkey reached 96. It has improved a great deal since, and is still clearly slower than with SpiderMonkey.

- **About a quarter of all time is waiting for memory.** Not in any one place: in hundreds, none with more than 1 %. This is what a scene graph is, and why a loop measured on its own tells you little. In a small loop everything is in the cache.
- **Prefetching helped a little.** Loops over lists of objects ask for the next few objects ahead of time. That gave 3 %.
- **Calls dominate what is left.** Look-ups in weak maps take 5 %, entering functions 3.4 %.
- **Vectors of numbers in objects** were ten times slower at one point, when several typed arrays in one loop competed for the same place in a small table. It happened in one start out of seventy. If something is slow now and then, it is worth starting it a hundred times.

## Things we tried that gave nothing

This list exists so that nobody repeats it without a new idea.

- Keeping freed heap blocks for a second (1.7 % at best, more memory).
- Huge memory pages for the heap (3 % on one page) or for code (nothing).
- Handling two neighbouring instructions as one in the interpreter (0.6 % slower, in two versions).
- Comparing the lengths of names first (1.2 % slower). A filter for missing names (0.8 % slower).
- Merging calls earlier in hot loops: 4 to 6 % on one page written for it, and 4 % slower in lodash with 12 % more processor time.
- Collecting less when a frame is replaced (3 to 7 % slower).
- Making machine code smaller. 95 MB of it cost about 3 %.
- Compiling sooner, in several variants. See [the compiler](JavaScript-Compiler.md#when-to-compile).

## Where to go next

In the order in which we would do them:

1. **Repeated layouts.** Two of Speedometer's apps, the ones that imitate news sites, force about 150 layouts per iteration by reading sizes between changes, and a third forces about 90. Styles and layout take a third of the total. Finding out why each of these is needed, and answering more of them from what is already known, is the best lead we have. It isn't in the JavaScript engine at all.
2. **A first tier** that makes machine code within microseconds, for the start of pages.
3. **Bindings made for our engine** rather than for an imitated interface, for the fifth of the time spent in DOM functions.
4. **`async` functions**: resuming in place instead of copying the state.
5. **The border to WebAssembly**, if real pages turn out to need it.

Work on the engine's raw speed is paused at the time of writing, with exceptions for what holds up large web apps. Sites that don't work matter more to people than sites that take 100 ms longer.
