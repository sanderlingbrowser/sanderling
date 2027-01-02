# Preparing PR #9 against Preview 33

The two external references are the published x86-64 Linux Preview 33 (`e67034cf`) and the executable already measured for PR #9 (`5ad30645`). The PR is based on Preview 25. A stock build of current main (`c7c8cb55`) provides a third comparison because the packaged release and main have different browser-shell code. The merge candidate (`1ad955ce`) uses exactly main's JavaScript engine, layout code and Cargo dependency lock. Its native x86-64 GNU/Linux compiler profile comes from the PR. [Release](https://github.com/sanderlingbrowser/sanderling/releases/tag/v0.1.0-preview.33) · [PR](https://github.com/sanderlingbrowser/sanderling/pull/9) · [Merge candidate](https://github.com/sanderlingbrowser/sanderling/commit/1ad955cee212ed056e0666e54e1c7f52713c2bf2)

Measure the original pricing and reporting pages under fresh navigation, with the same binaries in different orders on each hosted VM. Use within-worker comparisons for full pricing load, the first call, the eight warmed calls, full report load and report aggregation. Require the existing answer, geometry and rendered-frame checks. Record official Speedometer 3.1 results for the same executables. Check the two external references and the direct code parent for every proposed change. A favorable Speedometer score by itself cannot settle a page regression. [Pinned inputs and comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248297946)

The first independent trials vary the prepared call frame and the handling of repeated small JSON records. A third trial refreshes Linux profile data using an article, a mailbox, an app, a rail planner and a journal. The pricing and reporting pages and Speedometer stay out of training. Select the simplest candidate that recovers pricing load, warmed calls and report aggregation against both references while preserving the broader gains. Repeat the final selection on fresh workers before updating PR #9. Report remaining uncertainty if the workers disagree. [Training source](https://github.com/sanderlingbrowser/sanderling/blob/eb4ed836/.github/workflows/linux-native-training-33.yml)

## Shipped preview and PR head

In 18 official Speedometer sessions on three GitHub-hosted Linux VMs, shipped Preview 33 scored 27.50% higher than the existing PR (95% interval +19.95% to +35.53%). Separate groups of three pricing and three reports workers measured the elapsed times below. Each interval weights workers equally. [Original run and raw results](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248297983) · [Verified summary](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248297983/artifacts/18445119432)

| Elapsed time | Shipped Preview 33 vs PR #9 | 95% interval |
| --- | ---: | ---: |
| Pricing page load | +15.13% | +12.61% to +17.71% |
| First pricing call | +13.47% | +7.85% to +19.39% |
| Eight warmed pricing calls | +6.40% | +3.97% to +8.90% |
| Report page load | +16.38% | +4.15% to +30.04% |
| Report aggregation | +19.64% | +18.79% to +20.49% |

The earlier PR package used SHA-256 `3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6`. The Linux executable from the Preview 33 release used `15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9`.

## Original profile and JSON records

With the older PR profile selected, the merged source scored 4.30% below an otherwise identical current-main build (95% interval −5.76% to −2.83%). The 100 official sessions covered 58,000 timed actions. Relative to PR #9, the merge took 16.42% longer to load pricing, 8.65% longer on warmed calls and 24.49% longer on aggregation. These runs used six independent workers per business page. [Merge comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248297946)

On that same source and profile, a separate JSON trial reduced report aggregation time by 4.47% (−7.38% to −1.47%). Pricing load changed +0.65% (−6.47% to +8.31%) and Speedometer changed +0.12% (−0.90% to +1.15%). The JSON build still took 19.45% longer than the existing PR to aggregate. The trial reused bounded scratch space for small records and checked duplicate keys, nested records, escaped keys and revivers. A separate trial measures it with current main’s compiler profile. [JSON results](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248589809) · [Current-profile trial](https://github.com/sanderlingbrowser/sanderling/actions/runs/53253701450)

## Independent training and call entry

Training on five other pages recovered 6.69% on Speedometer against the older profile (+5.44% to +7.96%). Against the shipped release, the new profile scored −0.12% (−2.89% to +2.73%). Pricing load, warmed pricing and report aggregation were 13.11%, 7.93% and 19.79% slower than the existing PR. The training data and its 2.95 MB compressed Linux profile have stayed on the experiment branch. Precomputing closure frame arguments in a separate trial changed pricing load by −1.22% (−6.18% to +4.00%) and report aggregation by +3.12% (−1.59% to +8.05%) against its source parent. Neither trial supplies a merge candidate. [Training](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248136165) · [Profile comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53251055773) · [Call comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53248589900)

A six-order comparison rotated the existing PR, its symbolized rebuild and the merge. Report JavaScript took median times of 24.03, 24.37 and 28.19 ms, respectively. Script-thread CPU used 23.54, 23.58 and 26.38 ms per visit. More merge samples landed in generated functions and the interpreter's dispatch code. This prompted trials of the quick native-call path and guarded register-copy dispatch. [CPU study](https://github.com/sanderlingbrowser/sanderling/actions/runs/53255490937) · [Quick native calls](https://github.com/sanderlingbrowser/sanderling/commit/ef17b04355d86a52d38dcb531d4f912fd917c7dc) · [Register copies](https://github.com/sanderlingbrowser/sanderling/commit/b08327506642d3d891971f9bded46a93bb29f0c3)
