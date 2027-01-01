# Register liveness masks

The candidate's median Speedometer 3.1 score was 7.646 across a study of 72 official sessions and 41,760 timed actions. The released browser scored 7.516 on these workers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/86b949de0396088590d641bb81d92c7eda871fb7) · [Hosted workers and raw receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083812350)

| Measure | vs J8 parent | vs shipped 28 | vs shipped 27 | vs PR 9 |
|---|---:|---:|---:|---:|
| Score | -1.19% [-2.71, +0.34] | +0.57% [-0.70, +1.85] | +4.31% [+2.33, +6.33] | +10.59% [+8.01, +13.23] |
| Pricing load | -1.12% [-2.96, +0.75] | +3.63% [-0.81, +8.28] | +3.80% [-2.59, +10.61] | +14.67% [+12.11, +17.28] |
| First pricing calls | +0.91% [-2.43, +4.35] | +2.05% [-1.34, +5.56] | +3.60% [-0.67, +8.04] | +16.21% [+8.27, +24.74] |
| Warmed pricing calls | -0.50% [-7.72, +7.28] | -24.14% [-34.72, -11.85] | -1.96% [-5.53, +1.76] | +8.88% [+0.04, +18.51] |
| Report load | -1.86% [-9.29, +6.18] | -5.37% [-6.29, -4.44] | -2.63% [-3.49, -1.76] | +12.71% [+10.49, +14.97] |
| Aggregation | -1.54% [-14.83, +13.82] | -17.71% [-21.10, -14.18] | -15.90% [-17.27, -14.51] | +18.72% [+14.40, +23.21] |

Percent changes use a two-sided 95% interval across paired worker means. Higher scores and lower elapsed times are better. [Comparison methods and other trials](README.md)

The original build runner stopped during compilation of the browser integration harnesses. The separate recovery ran all ten integration suites against the original measured executable and repeated the J8 unit suites. [Recovery and test logs](https://github.com/sanderlingbrowser/sanderling/actions/runs/53089487032) · [Build statuses](gates.md)
