# Garbage collection and the JavaScript heap

The collector is our copy of paragc, the one j8 uses, in [js/vendor/paragc](https://github.com/sanderlingbrowser/sanderling/tree/main/js/vendor/paragc/src). It follows the Immix design: memory is divided into blocks of 32 KiB and lines of 256 bytes, new objects are placed one after the other into free lines, and objects in thinly used blocks are moved together, so that whole blocks can go back to the system. For a shorter telling, there is [a post on the blog](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/blog/04-moving-objects.md).

## Why objects move

A page that is open for a day allocates and drops gigabytes. If objects stay where they are, live ones end up scattered and pin a block of memory each. Every engine that keeps memory low over a long time moves objects, and memory was one of our two first goals.

The cost is that nobody may hold a plain address of an object across a collection. In an engine written for this it is a discipline. In our case the engine sits under Servo, which is written against SpiderMonkey. SpiderMonkey moves objects too, so Servo mostly has the discipline already. In the few places where it doesn't, such as a layout thread that remembers an element by its address, we had to find that out.

## Why every collection is a full one

Generational collection is the standard answer to garbage that dies young: collect only recent objects, and rely on a write barrier to know which old objects point to new ones. paragc can do this. We switched it off.

The reason is at the border. Servo holds references to JavaScript objects in Rust structures, and its `Heap<T>` type runs SpiderMonkey's barriers when they change. For our collector, those writes would have to report the *object that contains* the reference, which Servo doesn't know at that place. One missed barrier in several hundred thousand lines of DOM code means an object that is freed while in use. With a full collection each time, no barrier is needed for correctness ([gc.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/servo/mozjs/src/engine/gc.rs)), and a whole class of faults can't exist.

The same goes for incremental marking, where the collector works in slices while the page runs. It needs a barrier as well, so we don't do that either.

What we do about pause times instead:

- **Mark on several threads.** Marking 350 MB of live objects takes 208 ms with one thread, 108 with two and 57 with four. It scales nearly perfectly, so on a modern processor a full collection costs about what a careful incremental one does in all.
- **Return memory on another thread, in large pieces.** Giving back freed blocks took one system call for each 32 KiB, up to 7,800 in a row, on the page's own thread. Neighbouring blocks now go back together, and most of it happens on a thread. On the page's thread that part fell from between 108 and 118 ms to between 16 and 26 ms in a game that frees a lot.
- **Don't visit dead objects that need no cleaning up.** Most dead objects own nothing outside the heap. Blocks remember whether anything in them does.
- **Collect when nobody is looking.** See below.

## Collecting while idle

A collection that starts because the heap is full always starts while a script is running, and that is often the script that answers your click. So when the page's thread has nothing to do and a collection is nearly due, we do it then. The rules in [script_thread.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/event_loop/script_thread.rs) read like a list of regrets, since each was added after something went wrong:

- If the page draws with `requestAnimationFrame`, the idle collection may take 4 ms at most, judging by how long the last one took. Otherwise 100 ms.
- If a timer is due in less time than that, wait.
- Spend at most a tenth of the time on it.
- Look for a waiting message once more just before starting.
- If a frame has just been removed, collect at once: that was probably most of the garbage, and there won't be a better moment.
- Not while a page loads. Nearly everything that a page makes while it builds itself is still in use, so a collection finds little and holds everything up. The heap gets 96 MB of extra room during that time and is tidied a second after.

One idea that is tempting and wrong: move the finalizers of DOM objects off the pause and run them after it. Servo has weak references that can bring back an object until its finalizer has run, so a script could get hold of an object whose neighbours are already gone.

## Reading the native stack

The next problem came from a robot check on a large video site. It ran one long script that called native functions, which called back into JavaScript, which called native functions. In that state the engine never collected, because native Rust code on the stack may hold references that the collector doesn't know of. The page grew to 11.9 GB.

SpiderMonkey solves this by making all native code register its references. Chromium's Blink and Apple's JavaScriptCore solve it by looking at the native stack and treating every word that looks like an address of an object as one. We do the latter ([held.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8platform/src/held.rs)): when a collection starts beneath a native function, every word of the stack and the registers is examined. Whatever could be an address of an object keeps that object alive and in place. Rust code often keeps references in a `Vec` too, so blocks of ordinary memory that the stack points to are read as well, three levels deep.

This keeps a little too much, and never too little. It is also the reason why the browser has [its own memory allocator](One-Hundred-Percent-Rust.md#the-allocator): for every word on the stack we have to ask "is this address one of ours, and where does its block begin", and that has to take nanoseconds.

A test for this must allocate many objects and check that most of them go away, since any single one can be kept alive by a stale word.

## When to collect, and who decides

The engine's own rule is the common one. When the heap has grown by its own size since the last collection, but by at least 16 MB and with a cap on the growth of large heaps, it is time. Buffers outside the heap count too, with a limit of their own.

That isn't enough in a browser. To the engine, a removed frame or video is a few hundred bytes. In reality it keeps megabytes of decoded pictures, layout and style alive. Pages with advertising replace those all the time, and grew by hundreds of megabytes a minute while the JavaScript heap looked perfectly healthy. So a second rule looks at the memory of the *whole process* once a second (`keep_memory_low`), and collects when it has grown by a tenth, within limits of 64 to 128 MB, or more while a page is loading or animating. It never spends more than about a fiftieth of the time on that.

For games the rule is different again. If a page animates and its collections take longer than 50 ms, collecting is put off as far as is reasonable, because a stop of 100 ms in a game is visible and 100 MB aren't.

## Object layout

Values are 64 bits, with small integers, floats, and tagged pointers in one word. An object is 112 bytes: prototype, shape, elements, inline places for the first few properties, and a few words of state. That is large. V8 and SpiderMonkey need far less for a small object, and it is a good part of why we use more memory. One video page has 443,000 objects, for which our heap needed 112 MB and Chromium's 45.

We tried two things. Shrinking objects from 136 to 112 bytes saved 6 to 7 % of script memory, but no time. The opposite experiment told more: making each object 64 bytes *larger* made a 3D game 5 to 9 % slower. So size matters through the processor's caches, but modestly, and no small step will give much. Moving properties completely into the object, as other engines do, would be a deep change, and our estimate for that game was 4 %.

Placement helped more than size. After a collection, objects are put next to the ones they refer to, once a heap of 8 to 320 MB has stopped growing. In the same game that gave 3 to 7 %, and a news site's price table was built about 10 % faster.

## Freed memory

There are two tempting versions of the same idea here, one of which worked.

When the ordinary allocator frees pages, a program often wants the same amount again within milliseconds, and getting fresh memory from the system costs a page fault for each 4 KiB. Keeping up to 32 MB of freed pages for at most a second made Speedometer about 7 % faster and 40 real pages 9 % faster. Keeping 128 MB gave no more, and 8 to 16 MB or a fifth of a second gave less.

Doing the same for freed blocks of the JavaScript heap looked just as good in the first three runs, and in six pairs of runs it gave 1.7 % at most, two of them negative, while peak memory rose by 50 MB on pages with changing advertisements. It was withdrawn.

## What is left

- **Pauses in large heaps.** A game with 800,000 live objects still stops for something like 100 ms now and then. The honest fix is concurrent marking. paragc supports it, but it needs a barrier for every reference that Servo changes. An audit of where Servo writes such references would be the start of that work.
- **Object size**, as described.
- **`FinalizationRegistry` callbacks never run** in the browser. The standard allows that, but it isn't what people expect. The engine knows when they are due, and nobody asks it.
- **The full collection when a page is left** is worth its time. We tried leaving it out, which made things 7 % slower, since the next page then starts in a cluttered heap.
