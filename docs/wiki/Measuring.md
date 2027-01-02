# Measuring

Half of our optimizations did nothing. We know that only because we learned, slowly, to measure. This page collects how, and the ways we fooled ourselves. It may be the most useful one if you want to make the browser faster.

## Rules

**1. Compare in turns.** Never "ten runs of the old, then ten of the new". Computers get warm, other programs start, a cloud machine gets a new neighbour. Speedometer varied by 10 % between two *hours* on the same machine and the same program. Run old, new, old, new, and compare within each pair.

**2. Count pairs, not averages.** "Better in 12 of 12" is a result. "3 % better on average, with pairs between −8 and +11" isn't. For an effect of 3 %, we need a dozen pairs at least.

**3. Measure the same program twice.** Copy the old program under a second name and let it take part. If it differs from itself by 2 %, your 2 % mean nothing.

**4. Build both the same way.** Different flags, a different [record](Build-and-Releases.md#a-record-of-what-runs-often) or different symbol stripping move results by more than most changes.

**5. Look at the total.** A micro-benchmark that got three times faster says nothing about pages if that code was 1 % of the time.

**6. Write down what failed, with numbers.** Otherwise somebody builds it again in three weeks. It happened to us with [memory that was kept for reuse](Memory-Across-the-Browser.md#the-allocator). [What did not work](What-Did-Not-Work.md) is the result of this rule.

## How we were fooled

| What we saw | What it was |
|---|---|
| The ad blocker costs 15 % in Speedometer: 5.4 against 6.3 | One run each. Four pairs: no difference |
| A second run is 15 % faster | Machine code was kept from the first. Start the browser anew for each run |
| Keeping freed heap gains 3.5 % | Three runs. After six pairs: 1.7 % at best |
| Remembering files per site saves 0.3 s | Sixteen more visits: nothing |
| 1 GB of graphics memory leaks | [Windows' counter was wrong](WebGL-on-wgpu.md#a-leak-that-wasnt-one) |
| 30 MB leak with every film | The Linux C library had raised its threshold |
| A page suddenly loads very fast | It was the error page. Check what was loaded |
| Second visits are fast | With an empty cache on disk. With 200 MB in it, 3.1 s and not 1.3 |
| Everything is smooth at 60 Hz | [Half the rate at 144 Hz](Painting-and-Frame-Pacing.md#frame-pacing) |
| A drawing library looks slow, or fast | We drew the same shape at eight times the size. Large areas say nothing about small icons. Chromium with real pages is the better judge |
| The random test found nothing | It had timed out and written an empty file |

The right column could be named "what we would have published", and the left one "the first explanation that we liked".

## What to measure

**Loading.** Not the load event alone. What people see: the first change, the time until 98 % of the first screen is there, and how many visible steps it took. We record the screen and compare pictures. Each site is loaded for the first time, and for the second with everything in the cache.

**Recorded pages.** Real sites change by the minute, and ads by the second. For work on the engine, forty pages are recorded with all of their files, and played back from a local server that adds the delay and bandwidth of a real connection. Recordings lie as well: ads are missing, servers answer at once, times in scripts are wrong. So before a release, there is a round over live sites.

**Speedometer 3.1** measures small web apps in many frameworks. It is a good test for the engine as a whole and says little about loading. Our latest score is 11.6 with preview.28 on one Windows PC, where an early preview got 6.3 on 28 December 2026 and Brave 26. Ours is the median of three runs, the other two are single runs, and all are without ad blocking. The [goals](Roadmap.md) are 10 and then 15.

**Memory.** [Which number](Memory-Across-the-Browser.md#what-is-memory-anyway) matters, and several in a row.

**Processor use at rest.** Open a page, touch nothing, look at the processor. An open page once took [two and a half cores](Painting-and-Frame-Pacing.md#what-must-not-depend-on-the-page). No loading benchmark shows this. A battery does.

## Tools in the program

| Switch | Gives |
|---|---|
| `SANDERLING_SLOW_STEPS=<file>` | Each step of a page's thread longer than 20 ms, with its name |
| `SANDERLING_WEBGL_STATS=<file>` | Frames, pipelines, uploads, graphics memory, once a second |
| `SANDERLING_MEMORY_REPORT=<file>` | What takes memory, by kind and by page, every 30 s |
| `SANDERLING_PROCESSES=0` or `1` | Pages in one process or in several. Run both, and see what the sandbox costs |
| `--allow-ads` | One run without the ad blocker |
| `cargo run --release --bin bench` | Loads the pages in `pages/`, with times and memory |

For the processor, `perf` on Linux works as usual. For *waiting*, a profiler is the wrong tool, since it shows who works. A small library loaded with `LD_PRELOAD` around the system calls, which writes down who waits for whom and how long, has found more than any profiler.

## Making the machine worse

Developers' machines are too good. Most faults of users can be provoked:

- **One processor, shared** with several busy programs. It finds races.
- **A thread at the lowest priority.** It finds races between two particular threads.
- **A slow `fsync`** by `LD_PRELOAD`. It finds everything that waits for the disk.
- **A slow network** with 60 ms and 20 Mbit. It finds needless rounds.
- **A limit of 1,024 open files.** Cloud machines allow 20,000, which hid a crash on real Linux desktops for three versions.
- **A made-up display of 144 Hz.**
- **Software graphics.** But beware: compiling shaders on the processor takes so long that it hides everything else. Fill the driver's shader cache first.

## About our published numbers

They are our own, mostly from one PC or one cloud machine, and nobody has checked them. Where a number is in this wiki it is there to explain a decision, not as an advertisement. If you measure something else, tell us how. We would rather know.

## What is left

- **Published, repeated measurements** by a machine that does nothing else, for each version, with the method and the raw data.
- **Real computers**: a Mac, a laptop with a weak processor, Linux with a real graphics card.
- **Somebody else** who measures.
