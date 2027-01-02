# Pricing and reports CPU on the Preview 33 merge

Most of the extra compiler CPU on the merged pricing page came after the script finished. The original PR used 101 core-ms on its compiler workers from 250 to 750 ms after the HTTP response. The merge used 508 core-ms over the same interval. The script thread used less than 0.1 core-ms in both. The reports page's extra 19 core-ms of compilation came between 100 and 250 ms, with no script-thread samples in that interval. Those differences cannot account for the preceding JavaScript timings. [GitHub run](https://github.com/sanderlingbrowser/sanderling/actions/runs/53250399461) · [Raw samples](https://github.com/sanderlingbrowser/sanderling/actions/runs/53250399461/artifacts/18446473266)

| CPU used after response, mean core-ms per fresh process | 0–40 ms | 40–100 ms | 100–250 ms | 250–750 ms |
| --- | ---: | ---: | ---: | ---: |
| Pricing compiler, PR #9 | 7.0 | 103.0 | 281.5 | 100.6 |
| Pricing compiler, merge | 2.4 | 79.2 | 265.5 | 507.7 |
| Pricing script, PR #9 | 10.6 | 57.7 | 38.7 | 0.0 |
| Pricing script, merge | 8.4 | 54.1 | 47.0 | 0.0 |
| Reports compiler, PR #9 | 13.0 | 9.8 | 0.0 | 0.2 |
| Reports compiler, merge | 5.3 | 17.4 | 19.0 | 0.3 |
| Reports script, PR #9 | 12.7 | 8.7 | 0.0 | 0.0 |
| Reports script, merge | 7.8 | 16.8 | 0.0 | 0.0 |

On the merge, the pricing script spent an estimated 32.67 core-ms per visit in the interpreter's ordinary call handler, 11.75 in named reads and 11.17 in returns during the first 250 ms. Four script-thread samples across the six pricing runs fell in `Source::new` (0.17 core-ms per visit). The reports runs had zero samples there. Inlined work can be credited to the containing function. A trial that defers creating compiler snapshots has little direct evidence in these leaves. [Bytecode identifiers](https://github.com/sanderlingbrowser/sanderling/blob/c7c8cb551d60ea53be5d2e0e5adff9bd6ed862bd/js/crates/j8bytecode/src/isa.rs)

Across those 250 ms, the three largest resolved compiler leaf functions on pricing were Ion register allocation (74.25 core-ms per visit), allocator initialization (30.46), and live-range construction (22.04). Their reports equivalents were 8.75, 3.88, and 2.67 core-ms. The busiest identified reports script leaf was the JSON parser's value routine at 1.33 core-ms. Native symbol names were available for the merge only. Library calls, anonymous machine code, and gaps in the symbol table remain in the thread totals. [Matched native symbols](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248145570/artifacts/18446875419)

One GitHub Linux VM with four logical processors ran six reversed pairs per workload. The 24 normal `--measure` processes loaded the original page bytes, returned the expected JS totals and yielded 70,003 user CPU samples, taken every 250,001 ns of CPU time. The browser ran as the ordinary runner user. These measurements include sampling overhead and activity after the browser's load event. The first endpoint is when the HTTP server began returning the page. CPU summed across threads may exceed wall time. The reported pricing loads ranged from 151 to 276 ms, and reports from 78 to 103 ms. These timings describe this host. The separate matched benchmark establishes the performance comparison. [Full thread windows](windows.csv) · [Offline replay](../../tools/review_pr9_cpu_windows33.py)

### Repeated visits and the code cache

On three standalone visits to pricing, the merge built an average of 722.3 functions per process. The 390 jobs producing code eligible for another page used 439.3 of the 1,014.7 compiler core-ms. Reports built nine functions, with five eligible jobs using 24.2 of the 47.8 core-ms. Neither fresh workload obtained code from the cache. These counters include eligible jobs initially needed by the active page. [Fresh-process counters](https://github.com/sanderlingbrowser/sanderling/actions/runs/53251115937)

A normal browser then visited each page three times in one process, using a same-origin controller. An alternate controller put each visit in a separate site process. The inner pages and expected JS answers were identical in both cases. Each row represents three visits. Two independent trials produced the listed counts on each workload. [Workflow and raw logs](https://github.com/sanderlingbrowser/sanderling/actions/runs/53251889233) · [Controller](../../tools/return_pr9_shelf33.py)

| Page | Site process | Functions compiled for reuse | Cache lookups | Hits used | Bytes shared |
| --- | --- | ---: | ---: | ---: | ---: |
| Pricing | Shared | 390 | 948 | 944 | 1,090,022 |
| Pricing | Separate | 1,170 | 0 | 0 | 0 |
| Reports | Shared | 5 | 20 | 10 | 63,544 |
| Reports | Separate | 15 | 6 | 0 | 0 |

Returning to the same page reused compiled code on both workloads. A change in background scheduling should preserve that benefit. The separate-process comparison used loopback HTTP and measured a short session. The upstream HTTPS integration test covers persistent code across browser sessions. [Persistent-cache test](https://github.com/sanderlingbrowser/sanderling/blob/1ad955cee212ed056e0666e54e1c7f52713c2bf2/tests/lasting_code.rs)

### Reusing compiler scratch between JavaScript functions

The candidate gives each compiler worker a Cranelift context for JavaScript and clears it after a successful compile. A job producing 64 KiB of machine code or more releases its context. Failed compilation discards the partial context. The product's WebAssembly entry points still allocate their own context. [Candidate](https://github.com/sanderlingbrowser/sanderling/commit/1a92267a4cb2fba8fd3f2c3474270c7162df8622)

A diagnostic build ran every script compiler job twice on the same input, alternating which implementation ran first. Both implementations emitted identical machine-code bytes and entry offsets on all six visits. The time columns cover jobs that reused a context. They measure compiler thread CPU and exclude a worker's first job. [Comparison and raw per-job logs](https://github.com/sanderlingbrowser/sanderling/actions/runs/53252444382)

| Page, three fresh visits | Jobs compared | Identical bytes | Identical entry offsets | Jobs reusing a context | Fresh context, core-ms | Reused context, core-ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pricing | 2,232 | 6,755,784 | 4,960 | 2,226 | 2,358.9 | 2,340.8 |
| Reports | 27 | 313,944 | 123 | 21 | 85.9 | 80.5 |

The inputs, return values and CPU clocks come from normal browser navigations. Double compilation changes the timing of the worker queue. Ordinary product builds supply the end-to-end benchmark. [Product build](https://github.com/sanderlingbrowser/sanderling/actions/runs/53252124698) · [Matched product comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53252482620)

The uninstrumented candidate also passed the upstream WebAssembly and content-policy pages over file and HTTP. The permitted HTTP page recorded 3.74 core-ms in the WebAssembly compiler while exercising imported JS calls, a 100,000-iteration loop, SIMD and streaming. [Native Wasm page checks](https://github.com/sanderlingbrowser/sanderling/actions/runs/53254844052)

### Comparing script work with the older PR

Rebuilding the older PR with its original Rust compiler, package inputs and native profile reproduced the earlier training executable's text section. The measured PR package has a text section of equal length at a different offset, with 345,504 different bytes. Crediting only entire functions whose bytes were equal and unique in both executables identified 88 of its 473 native reports samples. That coverage leaves many possible explanations for the gap. [Symbol-recovery receipt](https://github.com/sanderlingbrowser/sanderling/actions/runs/53253011383) · [Per-function validation](https://github.com/sanderlingbrowser/sanderling/actions/runs/53253274680)

A second Linux VM rotated the measured PR, its symbolized rebuild and the merge through all six possible run orders for each original workload. This produced full native symbol maps for two separately measured builds. The first 250 ms after response covered script execution. Every visit returned the expected JS values. [Measurements, sample records and symbol tables](https://github.com/sanderlingbrowser/sanderling/actions/runs/53255490937)

| Workload and measure | Measured PR | Symbolized rebuild | Merge |
| --- | ---: | ---: | ---: |
| Reports JS, median ms | 24.03 | 24.37 | 28.19 |
| Reports script thread, mean core-ms | 23.54 | 23.58 | 26.38 |
| Reports load, median ms | 98.13 | 95.72 | 104.67 |
| Pricing initial calls, median ms | 6.59 | 7.39 | 8.20 |
| Pricing repeated calls, median ms | 36.16 | 36.92 | 39.45 |
| Pricing script thread, mean core-ms | 116.67 | 117.67 | 119.62 |
| Pricing load, median ms | 199.76 | 191.80 | 235.19 |

On reports, the merge spent 0.92 more core-ms per visit in runtime-generated code and 0.71 more in the interpreter's dispatch routines than the symbolized rebuild. Each category increased in five pairs and tied in the sixth. JSON and regular-expression functions used 0.29 and 0.13 fewer core-ms per visit respectively. The generated-code samples had no JS function names. On pricing, the largest increase for a single named routine was the interpreter's short named-property read, up 1.29 core-ms per visit. Compiler inlining changes where samples appear, and a six-pair sample has limited precision for individual functions.

### Which named-property reads can use a fixed cache position?

The ordinary named-read interpreter handler already checks the receiver's shape and slot before reading the value. Locating that cache uses an instruction-indexed feedback table. Among the 226 pricing samples in the symbolized rebuild and 257 in the merge, the cache-location instructions had 13 and 26 samples, respectively. The shape and ordinary-object checks had 75 and 78. The instructions for dispatching the next bytecode had 46 and 55. These are positions where the CPU was sampled. They cannot count rejected guards. [Instruction-level replay](https://github.com/sanderlingbrowser/sanderling/actions/runs/53256479324)

A separate instrumented binary counted short named reads in the interpreter. For property-cache positions zero and one, the trial's handler addresses the same cache directly. The observer checked each chosen position against the ordinary feedback table. An IC hit here means the existing short path returned a value. One visit per page produced the counts below. [Source trial](https://github.com/sanderlingbrowser/sanderling/commit/1a2a40a1699d8a8e1d2599d49b96869e168baec9) · [Raw counters and exact workloads](https://github.com/sanderlingbrowser/sanderling/actions/runs/53257199186)

| Page | All short named reads | Reads at the two fixed positions | Hits there |
| --- | ---: | ---: | ---: |
| Pricing | 1,706,368 | 1,706,367 | 1,705,808 |
| Reports | 110,757 | 5,418 | 5,413 |
| Article | 14,660 | 14,357 | 14,353 |
| Custom components | 62,655 | 50,954 | 37,265 |
| Speedometer Vanilla ES5 TodoMVC startup | 179 | 63 | 7 |
| Speedometer React TodoMVC startup | 3,284 | 1,586 | 1,302 |
| Speedometer Vue TodoMVC startup | 8,620 | 4,024 | 2,512 |

The browser executed the original application scripts, including the three pinned Speedometer builds. A load listener requested the count. Compiler instrumentation can change the time spent in each JIT tier. These counts measure exposure to the path.

Three GitHub Linux VMs then loaded the original pricing page with the four ordinary packages. Each ran twelve scored blocks in balanced order. Every build occupied every position three times per worker. The 95% intervals below use the three independent workers' median within-block log ratios. Negative percentages mean the trial took less time. [Original 144 scored visits](https://github.com/sanderlingbrowser/sanderling/actions/runs/53260007579) · [Verified report and raw data](https://github.com/sanderlingbrowser/sanderling/actions/runs/53260571654/artifacts/18449454147)

| Fixed-position trial relative to | Cold pricing calls | Warm pricing calls | Page load |
| --- | ---: | ---: | ---: |
| Merge | −6.0% [−17.7, +7.4] | +0.7% [−2.1, +3.7] | +0.2% [−3.6, +4.0] |
| Shipped Preview 33 | +1.1% [−9.0, +12.4] | −1.0% [−4.2, +2.3] | +2.5% [−0.3, +5.4] |
| Current PR | +24.1% [+20.2, +28.1] | +11.2% [−1.6, +25.7] | +16.0% [+13.7, +18.3] |

The fixed-position trial did not reduce overall pricing load in this screen. Its cold-call estimate favored the trial on each worker, with a wide interval. The source remains a staging experiment.
