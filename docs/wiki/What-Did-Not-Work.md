# What did not work

Things that we built or tried, measured, and threw away. Each took between an hour and several days. If you have one of these ideas, read the reason first. Perhaps it has gone away since. Then please try again.

## Speed of scripts

| Idea | What happened |
|---|---|
| A generational collector | paragc has one, and we switched it off. It needs a barrier at every store in Servo's code, and we can't be sure of all of them. [More](Garbage-Collection-and-Heap.md#why-every-collection-is-a-full-one) |
| Keeping freed blocks of the heap for a second | 1.7 % at best in six pairs, for 50 MB. Three earlier runs had promised 3.5 % |
| Huge memory pages for the heap | About 3 % on one React page |
| Leaving out the clean-up when a frame goes away | 7 % slower. A tidied heap is worth it |
| An ordinary collection at that point | 3 % slower |
| Compiling sooner | 15 % faster in a test shell, 10 % more script time over 40 pages in the browser. [More](JavaScript-Compiler.md#when-to-compile) |
| Pages that open sooner with machine code kept on disk | 19 % less processor time by the fourth start on local test sites. No page was ready sooner, and of four real sites three gained nothing sure. It is on since preview.29 all the same, to save work. [More](JavaScript-Compiler.md#code-that-outlives-its-process) |
| Remembering which long scripts a page asks for late, and compiling them ahead on the next visit | The main script of a large video site started 0.24 s sooner. At the end 17 pairs showed 2 % at most for the page |
| Collecting garbage later while a page builds itself | Five runs promised half a second. Eight pairs showed nothing |
| Other cores for the threads that compile | Nothing |
| Making compiled code twice as fast | Not tried, computed: it would win 6 % of Speedometer. Compiled code is only 11 % of the time there |

The lists of [the compiler](JavaScript-Compiler.md#what-we-tried-and-dropped) and of [performance](JavaScript-Performance.md#things-we-tried-that-gave-nothing) have more.

The last row changed how we work. In Speedometer, the C library's functions, the allocator, styles and layout together take more time than all JavaScript. A better compiler helps computations and not web apps.

## Loading

| Idea | What happened |
|---|---|
| Remember per site which files a page needs | A first run gave 0.1 to 0.3 s. Sixteen more gave nothing. [More](Page-Loading.md#ideas-that-gave-nothing) |
| Skip layouts while fonts are missing | Nothing |
| Decode pictures with SIMD or on the card | Decoding was 4 % of the time, and already on other threads |
| No garbage collection while loading | One site finished *later*, with 150 MB more |
| Show the old copy of a page first | Works, and we don't want it. [Why](Page-Loading.md#the-first-view-in-one-piece) |

## Graphics

| Idea | What happened |
|---|---|
| Prepare WebGL pipelines by guessing | 11 of 48 right, up to 280 MB, no fewer hitches. [More](WebGL-on-wgpu.md#pipelines-and-why-games-stutter) |
| Drop WebGL calls that change nothing | They are 12 % of calls and 1 to 2 % of the time |
| Prepare the painter's shaders for the OpenGL that Windows really uses | Until preview.31 they were prepared for another kind and not used. It is right now, and we measured no gain |
| Find the graphics memory leak | There was none. [More](WebGL-on-wgpu.md#a-leak-that-wasnt-one) |
| Drawing charts on another thread | Not finished. No certain gain, and pages may ask for the result at any time |

## Memory

| Idea | What happened |
|---|---|
| Compress memory ourselves | The system does it better. [More](Memory-Across-the-Browser.md#an-idea-we-said-no-to) |
| Options of mimalloc | None helped. We then [wrote an allocator](One-Hundred-Percent-Rust.md#the-allocator), for other reasons |
| Asking the system for memory in smaller steps | 7 to 32 MB less promised, none less used |
| Fewer threads for video decoding | Nothing. Decoders make their own |
| Decoding video on the processor to save graphics memory | Little less memory, and an empty battery |

## Video ads

[A table of its own](Ad-Blocking.md#ads-inside-videos).

## Building

| Idea | What happened |
|---|---|
| Optimize for size | 8 MB smaller, pages full of scripts up to 11 % slower |
| `panic = "abort"` | Smaller, but one page's fault would end the browser |
| A profile record without fixed names | It silently fitted nothing. [More](Build-and-Releases.md#a-record-of-what-runs-often) |

## Safety

| Idea | What happened |
|---|---|
| Forbid new machine code in a page's process | Then there is no JavaScript compiler. Compiling in another process might solve it |
| User namespaces for the Linux sandbox | Ubuntu restricts them now. Landlock and seccomp don't need them |

## Ways of working that failed

- **Fixing by reading the code.** For layout faults this gave one convincing wrong theory after another. Comparing sizes with Chromium, element by element, leads to the first wrong number in minutes.
- **Tests that check what the code does.** They pass, always. Tests that compare with another engine find things.
- **One large branch.** More than once, the same fault was repaired twice, in two ways. Small merges, several per day, have been better.
- **Believing a good number.** [Measuring](Measuring.md#how-we-were-fooled) has the collection.
