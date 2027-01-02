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
