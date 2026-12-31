# Small helper calls in hot loops

[Preview 22](https://github.com/sanderlingbrowser/sanderling/tree/5cfb2b7cc941ca7771a5de727ad094906b933168) now includes the [Windows compiler profile](../packaging/profile/README.md) used in the earlier trials. The only engine change here is in [J8’s call scheduling and inlining](../js/crates/j8executor/src/machine.rs). The two Preview 22 builds use the same dependencies, Rust toolchain and profile.

## What changed

During startup J8 can defer compilation to save worker time. At a hot threshold, a function with one busy loop and at most 48 bytecode instructions can start recording call targets during that wait. At least one call must have kept a single JavaScript target for half an observation interval. A call that has seen several targets rules the loop out.

An eligible wrapper can record its own calls for one interval. For a first, page-local compilation, J8 can then inline a wrapper and its immediate helpers. Each helper can contribute at most 32 instructions and the whole job has a budget of 64 extra instructions. The existing checks on call targets and the interpreter fallback still apply. No extra checks run on each interpreter dispatch. The [regression test](../tests/j8-loop-helpers.js) changes targets after warmup and in the middle of a loop.

## Preview 22 on Windows x64

Warmed pricing calls took **15.19% less time** than stock Preview 22. They were faster in all 40 paired tests. The effect on the full Speedometer 3.1 score was uncertain. The two VMs gave opposite signs for the difference against stock.

| VM | Preview 14 | Stock Preview 22 | With inlining | vs Preview 14 | vs stock |
| --- | ---: | ---: | ---: | ---: | ---: |
| [EPYC 7763](https://github.com/sanderlingbrowser/sanderling/actions/runs/52717163888) | 4.685 | 5.109 | 5.139 | +10.46% | +2.22% |
| [EPYC 9V74](https://github.com/sanderlingbrowser/sanderling/actions/runs/52728314889) | 6.172 | 6.619 | 6.585 | +6.55% | −0.35% |

Scores are medians of four complete sessions per executable per VM. Each round also included the earlier Preview 21 build with the PR changes. Both VMs used the same binaries by SHA-256. The [second run](https://github.com/sanderlingbrowser/sanderling/blob/ef7bd2a3ba1badad9e19a90558e0b996117f48ed/tools/bench_windows.py) swapped the two Preview 22 builds in each round. Each session used a fresh process, a visible 850 × 650 CSS pixel viewport at scale 1 and the unmodified benchmark. The score check included all 18,560 actions.

The paired changes below use geometric means of within-round ratios. Higher scores and lower times are better. The comparison with Preview 14 includes intervening releases. Only the stock Preview 22 column isolates the effect of inlining.

| Measurement | vs Preview 14 | Wins | vs stock Preview 22 | Wins |
| --- | ---: | ---: | ---: | ---: |
| Speedometer 3.1 | +8.49% | 8/8 | +0.92% | 5/8 |
| Pricing load | −46.23% | 40/40 | −23.05% | 29/40 |
| Cold pricing call | −7.43% | 34/40 | −2.98% | 22/40 |
| Eight warmed calls | −22.49% | 40/40 | −15.19% | 40/40 |
| Report load | −25.06% | 22/24 | −0.82% | 12/24 |
| Aggregation | −23.85% | 24/24 | −1.53% | 15/24 |

Stock pricing loads clustered in two bands. On the first VM, 10 of 20 stock loads took 456–490 ms. All 20 loads with inlining finished within 303 ms. On the second VM, seven stock loads and one modified load took at least 325 ms. The estimated savings against stock were 29.19% and 16.37% respectively.

Report load times split evenly against stock. Against the Preview 21 build with the PR changes, aggregation took 4.00% longer across the two VMs. The results varied substantially across individual runs.

All 384 separate page navigations returned their expected results. The [test job](https://github.com/sanderlingbrowser/sanderling/actions/runs/52717163888/job/163153589074) passed 42 enabled tests, with two ignored. Both Preview 22 builds matched on the JavaScript and DOM checks, 39 geometry and style observations and JPEG captures. JPEG compression can hide differences. LLVM reported some mismatched profile counters for both builds.

## Historical comparison against Preview 20

[Preview 20](https://github.com/sanderlingbrowser/sanderling/tree/76fd4652ccf809b1a493f36cef3f4fadc21b1669) already included integer batching and the grid layout changes. The Preview 20 and 21 trials below combined J8 inlining with the Windows profile that subsequently shipped in Preview 22.

The [direct comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52650492949) ran on one GitHub-hosted Windows Server 2022 VM with four logical processors, an AMD EPYC 7763 and Mesa software rendering. Previous PR means [e5b858e](https://github.com/sanderlingbrowser/sanderling/commit/e5b858e531eacdebbbcdaa0f8498678c46701aad), based on Preview 16. The [candidate binary](https://github.com/sanderlingbrowser/sanderling/commit/6429d44a7e5bc1bb98eea83dbba0522257b9944f) used the engine, lockfile and profile inputs in this change.

| Measurement | Preview 11 | Preview 14 | Previous PR | Preview 20 | Candidate |
| --- | ---: | ---: | ---: | ---: | ---: |
| Speedometer 3.1 | — | 4.712 | 4.607 | 4.698 | 4.994 |
| Card grid load, ms | 493.25 | 495.12 | 498.24 | 480.71 | 463.38 |
| First forced layout, ms | 114.32 | 109.08 | 120.64 | 111.70 | 103.20 |
| Layout after redraw, ms | 47.94 | 49.75 | 49.55 | 50.18 | 40.25 |
| Pricing load, ms | 502.16 | 496.33 | 239.39 | 496.36 | 225.51 |
| Cold pricing call, ms | 8.295 | 8.235 | 8.155 | 8.270 | 7.700 |
| Eight warmed calls, ms | 58.785 | 58.790 | 48.420 | 57.180 | 46.285 |
| Report load, ms | 197.366 | 189.879 | 124.687 | 125.654 | 119.758 |
| Aggregation, ms | 49.560 | 52.790 | 40.450 | 41.820 | 38.805 |

The table gives medians. Percent changes use the geometric mean of ratios within each round, so they can differ from ratios of the medians. Higher scores and lower times are better.

* The score rose 6.02% against Preview 14, 6.75% against Preview 20 and 8.88% against the previous PR. The candidate won all four rounds against each. Four rounds give limited precision.
* Warmed calls took 3.91% less time than the previous PR, winning 31 of 40 rounds. The approximate 95% interval for time was −6.89% to −0.84%. Aggregation took 5.59% less time, with a wider interval of −11.37% to +0.57%. Both intervals use a t interval on the mean log ratios of reversed pairs.
* The geometric mean of seven median navigation times fell 26.93% against Preview 11, 13.51% against the previous PR and 21.56% against Preview 20. These are local fixtures. Five share article or grid content with the profile training pages. Training excluded pricing, reports and Speedometer. Pricing loads clustered in two bands, and the size of the navigation gains varied across machines.

The [profile-only comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52641538965) gained 6.47% in Speedometer against stock Preview 20. In the [separate inlining experiment](https://github.com/sanderlingbrowser/sanderling/actions/runs/52642171861), the profile alone took 12.32% longer than the previous PR on warmed calls. Bounded inlining cut that time by 11.99%, with a −0.03% change in the score against the profile alone. Scheduling calls earlier without the inlining budget hurt pricing performance.

## Replication on nine Windows VMs

The Preview 20 candidate beat Preview 14 in all 36 paired rounds, with a geometric mean gain of 6.44%. The executable hashes matched across jobs for each respective build. Each row gives the median of four complete Speedometer 3.1 sessions per build on one VM. Compare scores within each row, since the VMs differ in speed.

| Run | CPU | Preview 14 | Candidate | Paired gain |
| --- | --- | ---: | ---: | ---: |
| [Inlining](https://github.com/sanderlingbrowser/sanderling/actions/runs/52642171861) | Xeon 8573C | 4.946 | 5.206 | 4.80% |
| [Direct comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52650492949) | EPYC 7763 | 4.712 | 4.994 | 6.02% |
| [Code cache](https://github.com/sanderlingbrowser/sanderling/actions/runs/52651302914) | EPYC 9V74 | 6.191 | 6.543 | 5.83% |
| [Compiler](https://github.com/sanderlingbrowser/sanderling/actions/runs/52658175095) | Xeon 8573C | 5.069 | 5.412 | 7.19% |
| [DOM notifications](https://github.com/sanderlingbrowser/sanderling/actions/runs/52660470079) | EPYC 9V74 | 5.890 | 6.228 | 5.82% |
| [Code placement](https://github.com/sanderlingbrowser/sanderling/actions/runs/52660985494) | EPYC 7763 | 4.741 | 5.146 | 8.82% |
| [Property reads](https://github.com/sanderlingbrowser/sanderling/actions/runs/52668816343) | EPYC 9V45 | 8.456 | 9.055 | 7.23% |
| [Preview 21 comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52671126187) | Xeon 8573C | 5.107 | 5.444 | 5.97% |
| [Reverse order](https://github.com/sanderlingbrowser/sanderling/actions/runs/52682823985) | EPYC 9V45 | 8.057 | 8.498 | 6.34% |

Against the previous PR, warmed pricing calls took 1.62% less time overall and won 143 of 200 pairs. Estimates on individual VMs ranged from 3.91% faster to 1.38% slower. Report aggregation took 6.43% less time and won 87 of 116 pairs. Each VM has equal weight after taking the geometric mean of its paired time ratios.

The experiments with code caching, compiler workspaces, DOM notifications, LLVM block placement and property reads remain on the benchmark branch. None showed a clear improvement over the candidate in four paired rounds.

## Applying the change to Preview 21

The [Preview 21 comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52671126187) also built [stock Preview 21](https://github.com/sanderlingbrowser/sanderling/tree/9e6176c0d6c8c09a734946796c67435bbfc6b403) and [Preview 21 with this change](https://github.com/sanderlingbrowser/sanderling/tree/5040dd9d34ac8da295c41ce9e57d9de72b2894d4). Both used the same toolchain and lockfile. The compiler reported some mismatched profile counters on both builds. All 192 pricing and report navigations returned the expected results. The two Preview 21 builds matched on the DOM fixture, 39 layout and style records and JPEG captures.

| Measurement | Preview 14 | Preview 20 with change | Stock Preview 21 | Preview 21 with change | Paired change vs stock 21 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Speedometer 3.1 | 5.107 | 5.444 | 5.134 | 5.442 | +6.40% |
| Pricing load, ms | 418.468 | 327.826 | 426.894 | 417.154 | −10.38% |
| Warmed calls, ms | 56.550 | 45.880 | 54.520 | 46.510 | −14.89% |
| Report load, ms | 180.379 | 112.395 | 178.972 | 116.947 | −16.21% |
| Aggregation, ms | 45.840 | 36.590 | 38.360 | 36.870 | −3.34% |

The modified Preview 21 won four of four Speedometer rounds against each of Preview 14 (+6.55%) and stock Preview 21 (+6.40%). Its score was close to that of the Preview 20 candidate (+0.55%, two wins). The paired changes use the individual rounds, so they can differ from ratios of the displayed medians.

Warmed calls beat stock Preview 21 in all 20 pairs. Compared with the Preview 20 candidate, pricing loads took 19.46% longer and report loads took 8.92% longer. Both comparisons varied widely. The approximate 95% intervals were −4.53% to +49.48% and −12.81% to +36.07%, respectively. This run leaves the change in navigation time between the two candidates uncertain.

The [second VM](https://github.com/sanderlingbrowser/sanderling/actions/runs/52682823985) reused the same executables. The Preview 21 candidate scored 8.603 against the Preview 20 candidate’s 8.498 and Preview 14’s 8.057. Across both VMs the Preview 21 candidate scored 0.29% higher than the Preview 20 candidate, with four wins in eight rounds. Pricing loads took 9.81% longer overall, with 20 wins in 40 pairs. Report loads took 5.71% longer, with 14 wins in 24 pairs.

A separate [experiment with builtin calls](https://github.com/sanderlingbrowser/sanderling/actions/runs/52674102454) initially gained 1.07% over the Preview 21 candidate. Reversing the order on the second VM gave a 1.21% loss. The combined result was −0.07%. This experiment stays on the benchmark branch.

### Preview 21 results across four Windows VMs

The same Preview 21 executable with this change beat Preview 14 in all 16 paired Speedometer 3.1 rounds. The geometric mean of the within-round score ratios gave a 7.24% gain. Each row shows medians from four complete sessions per build. The SHA-256 hashes for each build matched across VMs.

| Run | CPU | Preview 14 | Preview 21 with change | Paired gain |
| --- | --- | ---: | ---: | ---: |
| [Initial comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52671126187) | Xeon 8573C | 5.107 | 5.442 | 6.55% |
| [Builtin calls](https://github.com/sanderlingbrowser/sanderling/actions/runs/52674102454) | EPYC 9V74 | 6.089 | 6.481 | 7.86% |
| [Reverse order](https://github.com/sanderlingbrowser/sanderling/actions/runs/52682823985) | EPYC 9V45 | 8.057 | 8.603 | 6.37% |
| [Compiler passes](https://github.com/sanderlingbrowser/sanderling/actions/runs/52688489894) | EPYC 7763 | 4.658 | 5.049 | 8.19% |

The same four VMs also ran the pricing and report fixtures in fresh processes. The table gives geometric means of paired time ratios. A negative change means less time. Wins count pairs where the modified Preview 21 finished sooner.

| Measurement | vs Preview 14 | Wins | vs earlier PR at e5b858e | Wins |
| --- | ---: | ---: | ---: | ---: |
| Pricing load | −28.34% | 60/80 | −0.85% | 47/80 |
| Cold pricing call | −7.57% | 67/80 | −3.07% | 59/80 |
| Eight warmed calls | −18.52% | 80/80 | −1.48% | 53/80 |
| Report load | −19.95% | 42/48 | −9.64% | 35/48 |
| Aggregation | −22.66% | 48/48 | −5.58% | 33/48 |

Pricing loads varied widely against e5b858e, from 18.15% faster to 15.96% slower across hosts. The data gives little confidence in an improvement on that measure.

The last run also tested two changes to J8’s compiler passes. Together they cut [isolated compile time](https://github.com/sanderlingbrowser/sanderling/actions/runs/52687659524) by 4.53% across 96 jobs with identical machine code and entry points. Relative to this PR on Preview 21, Speedometer rose 0.66% (approximate paired 95% interval −1.40% to +2.77%) and aggregation took 5.10% longer (−8.20% to +20.33%). Both changes remain on the benchmark branch.

## Reproduction

Use the [comparison workflow](https://github.com/sanderlingbrowser/sanderling/blob/fdca7abec1260a4b1c5d538a4440a1d0a0391dee/.github/workflows/speedometer-windows.yml) for build identifiers, binary hashes, software graphics and ordering. The browser builds used the preview profile. The [Speedometer driver](../tools/bench_speedometer.py) runs [Speedometer 3.1](https://github.com/WebKit/Speedometer/tree/1386415be8fef2f6b6bbdbe1828872471c5d802a) in a visible 850 × 650 CSS pixel window at scale 1 with a fresh profile. Each build runs once in each position. Each of the 16 sessions includes all 10 iterations, 20 suites and 580 actions.

For page measurements, use distinct executable names and a new output file for each page. For example, on Windows, from the repository root, with both build directories on hand, run

    python tools/bench_engine.py before/stock.exe after/candidate.exe --page pricing --rounds 40 --output pricing.jsonl

The harness uses loopback HTTP and a fresh process for each navigation. Orders are shuffled and then reversed. Pricing measures one cold call, runs twelve warmups and times eight calls together. Use 20 rounds for `reports` and eight each for `app`, `layout`, `components`, `article` and `suite`. All 500 navigation results matched their expected values.

The [agent checks](https://github.com/sanderlingbrowser/sanderling/actions/runs/52654851160) ran seven tests against the same candidate executable. The [loop comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/52642171861) also checked repeated visits, DOM state, 39 geometry and computed-style records and JPEG captures. Equal JPEGs cannot establish pixel equality. The timings cover Windows only.
