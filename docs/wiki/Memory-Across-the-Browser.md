# Memory across the browser

What the JavaScript heap does has [a page of its own](Garbage-Collection-and-Heap.md). This one is about everything else: pictures, films, tabs, caches, the allocator, and how to find out where memory goes.

Our measurements are from single machines. preview.11 took about 720 MB for one playing YouTube video, and about 830 MB for a large news site after scrolling. Those numbers are in the README because they aren't good.

## What is "memory", anyway

Three numbers that look alike and mean different things:

- **In RAM and ours alone** (private working set). It is the column in Windows' Task Manager, and what people compare. The system can shrink it by compressing.
- **Claimed** (private bytes, or commit). What the system has promised us. It counts against a limit even if never touched.
- **Shared**. Pictures that travel between processes are here. Neither of the other two shows them.

We have fooled ourselves with each. A change that made pictures reuse shared memory halved the page faults of a video, and moved the number in Task Manager by nothing. Asking Windows to trim our program after a minute without input takes the first number from 497 to 69 MB on a news page, and the second not at all. The system has compressed it, which is real, but no achievement of ours.

Say which one you mean, and measure all processes together.

## Things that were kept for nobody

By far the largest gains came from pages that should have been gone.

A garbage collector frees what nobody can reach. In a browser, "nobody" includes the network, storage, timers and other processes, and each of these holds a handle to a page while something is running. If one forgets to let go, the page stays, with its frames, its scripts and its pictures. Over some weeks we found:

- a page with an open IndexedDB database,
- a page with a `MutationObserver`,
- a page in which a request had been cancelled before its answer came, since the task waiting for the answer waited forever,
- the stand-in object for a frame of another site,
- the threads of ended workers,
- blobs whose address was revoked.

Six channel pages of a video site, one after the other, took 3.1 GB before and 1.8 after.

None of these is found by looking at one page. The method is dull. Open a page, go to a small one, collect garbage, count what is alive by kind, and do it again with one feature added. [A test](https://github.com/sanderlingbrowser/sanderling/blob/main/tests/growth.rs) does this for the ones that we know.

A second kind was invisible to the collector. A removed `<video>` or `<iframe>` is a small object in JavaScript that holds dozens of megabytes elsewhere. The collector goes by the size of its own heap, sees nothing growing, and doesn't run. Now the page's thread watches the memory of the whole process, and asks for a collection when something large may have become free.

## Pages kept on purpose

**For Back.** Servo keeps up to 20 earlier pages of a tab alive, at around 200 MB each for news sites. We keep one, for five minutes. After that, Back loads it again, mostly from the cache, and scrolls to the old place. Pages where you typed something stay longer, as does the answer to a form, because loading that again would send the form again.

**Resting pages.** Between "open" and "asleep" there has been a third state since preview.28. A page that nobody has seen for ten seconds goes on running, but gives away what can be made again: compiled code, pictures, garbage. On Windows, the system may then use the memory of what is left until the page needs it ([script_thread.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/event_loop/script_thread.rs), `rest_while_hidden`). A page that can be heard or is in a call doesn't rest. This is the work of [@OmerWow](https://github.com/OmerWow), in [pull request 18](https://github.com/sanderlingbrowser/sanderling/pull/18). In the test there, with 50 tabs on one Windows PC, the tabs held 10.9 GB in RAM a minute after the last was opened, and 2.5 with the change. What the system had *promised* them hardly changed, from 11.8 to 11.3 GB. So the saving is real when other programs need the room, and a tool that shows the second number won't show it.

The same pull request found out why many tabs never slept. One video site sets its title after loading, which counted as news. An encyclopedia sets its radio buttons by script, which counted as typing. Rules about when something *may* sleep need a look at who keeps them awake.

**Sleeping tabs.** A tab that you haven't looked at for ten minutes gives up its page and keeps its address, history, `sessionStorage` and scroll position. Seven news sites in seven tabs took 1,168 MB when just opened and 447 asleep, on Linux. Tabs that play something, where you have typed, whose title changes in the background, or that have opened others stay awake. `sleep_after_minutes` in the settings changes or stops it, down to one minute. If a Windows computer has less than a tenth of its memory left, a minute is enough anyway. When a tab wakes up, films go on where they were.

## Films

A film from a site like YouTube arrives in pieces that a script puts into a buffer. The script may never take anything out. Our buffer dropped old pieces only when it reached 100 MB, which at one common quality takes six minutes, so memory climbed for six minutes. Now what has been played goes after 30 s, except for 16 MB, so that a small jump back costs nothing.

Why not lower the 100 MB? A full buffer is reported as an error to the script, and not every site handles that.

Decoders are the other part. A paused video keeps its decoder, with a set of decoded pictures of 3 MB each, on the graphics card or in memory. Decoders are given back after 15 seconds in pause, after 2 at the end, and after 1 if the film never started. Four idle videos went from 182 to 36 MB. In a tab that has been hidden for ten seconds, pictures aren't decoded either, unless a script reads them. The sound goes on. The film picks up again from the last full picture before the place where it stood.

## Caches with limits

Servo's caches mostly had limits on the *number* of things, or none. Each now has one in bytes, and most have a time as well.

| What | Limit | When idle |
|---|---|---|
| Files from the network, in memory | 64 MB | 12 MB after 30 s |
| Media files there | 8 MB | |
| Decoded pictures that nobody shows | 32 MB | 10 s |
| Pictures sized for layout | 64 MB | 10 s |
| Machine code, per site and in all | 4 and 48 MB | |
| Freed pages kept in the allocator | 32 MB | 1 s |

Where the numbers come from is mostly a measurement of a few sites, and good sense. If you have a better one with numbers, we will take it.

## The allocator

Since the change to [100% Rust](One-Hundred-Percent-Rust.md#the-allocator), the browser has an allocator of its own, in [memory/](https://github.com/sanderlingbrowser/sanderling/blob/main/memory/src/lib.rs). The one thing to know here is the trade between speed and size. Giving an empty page back to the system and asking for it again costs a page fault for each 4 KB, plus the time in which the system fills it with zeros. Speedometer does this a hundred thousand times. Keeping up to 32 MB of emptied pages for up to a second gave 7 % there and 9 % on forty recorded pages. More memory or more time gave nothing further.

We tried the same with the JavaScript heap. Three runs promised 3.5 %. Six careful pairs then said 1.7 % at best, with two of the six going the other way, at a cost of 50 MB. It isn't in.

## Threads

Servo gives each site its own style threads, and each runtime its own helper threads. On a processor with 20 threads, that made 19 idle threads for every site and frame, each with a stack and pieces of the allocator. All of this work now shares one pool of at most eight per process.

## An idea we said no to

It was suggested to compress memory ourselves, and expand it on access. The measurements were tempting: with LZ4, a page's memory becomes four times smaller, and one fifth of it is only zeros. But an object can only be compressed if every access to it goes through a check, and accesses to memory are most of what a browser does. Operating systems do this in hardware, with page tables. All three of ours compress memory that isn't used. So the right move was to tell them early what isn't used, and that is what the program does after a minute without input.

## Finding out where it goes

- `SANDERLING_MEMORY_REPORT=<file>` writes a line of JSON every 30 seconds, with what takes memory by kind and by page, graphics memory included.
- [heaptrack](https://github.com/KDE/heaptrack) on Linux shows who allocated.
- Measure with several films or sites *in a row*. A single one tells you the size, and only a row tells you the slope.
- Wait before you read a number. Up to a minute passes before things are given back.
- On Linux, before blaming a page, look at the C library. It gives large blocks back at once, but only until the first one is freed. Then it takes that size for common, and keeps such blocks for the thread. Each film has threads of its own, so about 30 MB stayed for every film in full HD that had ever been played. If you set the threshold yourself, the library stops learning, and that is all that [the repair in preview.25](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-allocator/lib.rs) does. Rust code uses our allocator. The system's decoders and drivers use the library's.

## What is left

The goal for 1.0 is a playing video in no more memory than the established browsers use, and ordinary tabs close to theirs.

1. **The main process** holds more than it should, mostly graphics: surfaces, textures and what the drivers keep.
2. **JavaScript objects** are too large. See [there](Garbage-Collection-and-Heap.md#what-is-left).
3. **Data that is held twice**, such as the text of scripts and the bodies of answers.
4. **Pages with ads allowed** still climb slowly over a long time.
5. **A limit for each page**, so that one can't take all there is.
