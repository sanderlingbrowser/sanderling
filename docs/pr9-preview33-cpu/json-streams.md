# Report aggregation on repeated and distinct inputs

Three GitHub-hosted Linux VMs ran 12 blocks per page. Each block timed the same three browser builds in fresh processes. Every page used each of the six possible orders twice per host. The two candidate commits share parent `4718ab0c`. All 432 timings returned the expected totals, and a separate JavaScript fixture checked real browser behavior in each installation. [Workflow and individual receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53279538223)

The first page is the original report aggregation workload. Each stream checks all version buckets and platform counts against independently computed totals. The repeated stream presents 30 distinct records as 6,000 separately read strings. The distinct-spelling stream uses 6,000 exact inputs for the same logical records. The varied-version stream contains 5,403 distinct records and crosses the application's 40-version limit. The SHA-256 of each page matches the earlier preview 33 and PR comparison. [Original fixture source](https://github.com/sanderlingbrowser/sanderling/blob/4bf2a66ae6059881b3c16b1ec24bb4736acb50af/tools/pr9_report_batches33.py) · [Earlier reference comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53275779197)

Relative elapsed time for aggregation against the common parent appears below. The intervals use the three independent workers' mean within-block log ratios and Student's t with two degrees of freedom. Negative percentages mean faster. [Paired results and individual host medians](https://github.com/sanderlingbrowser/sanderling/actions/runs/53279538223/artifacts/18458656560)

| Input | JSON primitive template `f4dd4698` | Private array-loop callback `472b06c6` |
| --- | ---: | ---: |
| Original reports | −3.79% [−11.01%, +4.03%] | +2.24% [−6.08%, +11.29%] |
| Repeated, 30 records | −5.48% [−15.27%, +5.45%] | −2.25% [−6.43%, +2.11%] |
| 6,000 distinct spellings | −1.78% [−5.92%, +2.53%] | +4.13% [−7.24%, +16.89%] |
| 5,403 varied records | −1.45% [−5.63%, +2.91%] | −0.03% [−5.33%, +5.58%] |

All three hosts saw faster aggregation on repeated records with the template. The interval includes zero, and whole page load moved by +0.23% [−4.10%, +4.77%]. For the varied-version page, whole page load moved by +1.25% [−5.56%, +8.55%]. These measurements support holding the realm cache out of the PR. The varied-input regressions against the previous PR still need a fix. [Candidate source](https://github.com/sanderlingbrowser/sanderling/commit/f4dd469808f1772f008d60ae331d4b0b45b645da) · [Callback candidate](https://github.com/sanderlingbrowser/sanderling/commit/472b06c69460b03c77a2ad0d2c88f76929bf1a2c)
