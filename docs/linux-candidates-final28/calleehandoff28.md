# Prepared callee dispatch

The candidate's median Speedometer 3.1 score was 7.821 across a study of 72 official sessions and 41,760 timed actions. The released browser scored 7.738 on these workers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/cd5cc6d2d1d445ca005be79e89c9f8664367079a) · [Hosted workers and raw receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091341266)

| Measure | vs J8 parent | vs shipped 28 | vs shipped 27 | vs PR 9 |
|---|---:|---:|---:|---:|
| Score | -0.34% [-2.00, +1.36] | +1.89% [-0.47, +4.30] | +5.44% [+4.09, +6.80] | +14.40% [+12.94, +15.87] |
| Pricing load | -0.96% [-6.41, +4.81] | +3.33% [-2.95, +10.00] | +3.05% [-4.12, +10.76] | +13.76% [+6.60, +21.40] |
| First pricing calls | -1.65% [-9.52, +6.91] | +1.79% [-3.94, +7.85] | -2.08% [-4.04, -0.08] | +15.84% [-4.93, +41.15] |
| Warmed pricing calls | -0.30% [-9.33, +9.63] | -22.82% [-29.32, -15.72] | -1.45% [-7.47, +4.97] | +10.58% [+7.73, +13.50] |
| Report load | +0.19% [-1.12, +1.51] | -5.60% [-11.79, +1.03] | -3.66% [-8.86, +1.84] | +13.31% [+8.83, +17.98] |
| Aggregation | +0.05% [-8.11, +8.93] | -16.91% [-20.58, -13.08] | -17.07% [-25.33, -7.89] | +15.25% [+6.33, +24.93] |

Percent changes use a two-sided 95% interval across paired worker means. Higher scores and lower elapsed times are better. [Comparison methods and other trials](README.md)
