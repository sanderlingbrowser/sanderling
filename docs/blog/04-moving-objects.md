# Moving objects under a running browser

*Inside Sanderling's engines, part 4 of 7. [All posts](README.md)*

A page creates objects all the time and never says when it is done with them. The garbage collector finds the ones that nothing can reach any more, and takes their memory back.

Ours also *moves* the objects that survive. In a browser that is a delicate thing to do, because half of the program is not JavaScript and holds on to the same objects.

## Why move anything?

Our heap is made of blocks of 32 KB, cut into lines of 256 bytes. This layout comes from [Immix](https://www.cs.williams.edu/~dbarowy/cs334s18/assets/immix-pldi-2008.pdf), a collector design from 2008, by way of [paragc](https://crates.io/crates/paragc), the collector that j8 is built on.

After a page has loaded, many blocks hold a few objects that live on, between large holes. The system can only take back memory in whole pages, so one small survivor can keep much more than itself occupied.

The collector therefore picks blocks that are less than half full, copies what is alive into other blocks, and updates every reference on the way. The emptied blocks can go back to the system. For a tab that stays open all day, that matters more than speed.

## Two kinds of owners

The updating only works if the collector knows every place that holds an address. Inside the JavaScript heap it does. But every element of a page exists twice: as a Rust structure in Servo, and as an object that scripts can see. Each points to the other.

This led to three decisions.

**Every collection is a full one.** Many engines collect new objects often and old ones rarely. For that, the collector must hear of every old object that starts to point to a new one. Servo does not report this to our heap, so we always look at everything. In return, a stored value needs half the room, because it carries no bookkeeping, and a write to memory is just a write.

**No small steps.** For a similar reason we cannot spread one collection over many short pauses. A collection stops the page once, so it has to be quick, or come at a good moment.

**A stack we cannot read exactly.** Suppose a script calls `sort`, which is Rust, which calls a comparison function in JavaScript. The Rust code in the middle has object addresses in its variables, and nobody can say which words on the stack they are.

At first we never collected in that situation. That works until a page does all of its work inside such a call, and memory grows without limit.

Now the collector reads every word on the stack and in the registers, and follows the ones that point to memory our allocator gave out. Any object that a word *might* point to stays alive, and stays where it is. This keeps a little too much, which is safe. [held.rs](../../js/crates/j8platform/src/held.rs) does it.

It is also one reason why we wrote our own [memory allocator](../../memory/src/lib.rs). All of its memory lies in one stretch of addresses, so asking "is this ours?" for every word on the stack is cheap.

## Machine code and moving targets

Compiled code likes to remember addresses. A loop over a large array of numbers wants to know where the numbers are, and not to ask again for each one.

We keep such knowledge in tables, and each entry carries a number. When objects may have moved, the current number changes, and every entry with an old one is worthless at once. Nobody has to go and find them. Checking that is a single comparison, and a loop does it once and then runs freely until something could have changed.

## Making the stop shorter

When we measured the pauses in a large 3D game, much of the time was not in finding garbage. It went into giving memory back, block by block, with one call to the system for each. There were up to 7,800 of them.

Four changes helped:

- neighbouring blocks go back with one call, and large numbers of them on a separate thread
- dead objects that own nothing are skipped without looking at each
- large buffers are freed on a thread of their own
- marking uses up to eight threads

With 350 MB alive, marking took 208 ms with one thread, 108 with two and 57 with four. Freeing memory on the page's own thread fell from between 108 and 118 ms to between 16 and 26. Both are from development builds on Linux.

The other half of the answer is timing. If a page has nothing to do and has already used up half of the room before the next collection, we collect right then, while nobody is waiting.

## The honest part

We still use too much memory. In Octane, Boa needs about a fifth of what we do. One 3D city took up to 3.6 GB in preview.11.

Pauses are shorter, but they are not gone. A game with a large heap can still miss frames when a collection comes at a bad time. Collecting in small steps would fix that, but Servo would have to tell us about every change to a reference first, and today it does not.

**Next:** WebGL without OpenGL (coming soon)
