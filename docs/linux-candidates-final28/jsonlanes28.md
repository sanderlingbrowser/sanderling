# JSON member-name and string scanning

The candidate's median Speedometer 3.1 score was 9.261 across a study of 72 official sessions and 41,760 timed actions. The released browser scored 9.066 on these workers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/11d43081d751d42bbc24c61e263bfd91e15622d2) · [Hosted workers and raw receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084999609)

| Measure | vs J8 parent | vs shipped 28 | vs shipped 27 | vs PR 9 |
|---|---:|---:|---:|---:|
| Score | -1.12% [-2.71, +0.50] | +1.32% [-1.78, +4.52] | +5.33% [+2.36, +8.39] | +13.14% [+10.40, +15.95] |
| Pricing load | -0.60% [-2.98, +1.84] | +6.16% [+0.49, +12.16] | +3.87% [-6.41, +15.27] | +16.45% [+11.53, +21.59] |
| First pricing calls | +3.04% [-9.77, +17.68] | +2.06% [-10.00, +15.74] | +1.43% [-6.27, +9.77] | +13.14% [+5.03, +21.87] |
| Warmed pricing calls | -0.51% [-6.93, +6.35] | -20.52% [-26.69, -13.83] | -1.64% [-6.10, +3.04] | +9.70% [+3.78, +15.96] |
| Report load | -0.40% [-7.30, +7.02] | -2.51% [-9.24, +4.72] | -1.94% [-4.98, +1.20] | +16.74% [+11.55, +22.17] |
| Aggregation | -0.10% [-5.76, +5.89] | -15.72% [-23.18, -7.53] | -16.76% [-17.43, -16.08] | +18.69% [+12.42, +25.30] |

Percent changes use a two-sided 95% interval across paired worker means. Higher scores and lower elapsed times are better. [Comparison methods and other trials](README.md)

The original build runner stopped during compilation of the browser integration harnesses. The separate recovery ran all ten integration suites against the original measured executable and repeated the J8 unit suites. [Recovery and test logs](https://github.com/sanderlingbrowser/sanderling/actions/runs/53093793100) · [Build statuses](gates.md)
