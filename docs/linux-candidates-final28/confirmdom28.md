# DOM attributes with whole-program linking

The candidate's median Speedometer 3.1 score was 8.203 across a study of 144 official sessions and 83,520 timed actions. The released browser scored 7.841 on these workers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/ffc102c2539cce2942f99e08f7137b638dc051df) · [Hosted workers and raw receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091411225)

| Measure | vs J8 parent | vs linking only | vs shipped 28 | vs PR 9 |
|---|---:|---:|---:|---:|
| Score | +1.17% [-0.57, +2.93] | -0.73% [-1.89, +0.44] | +2.91% [+1.11, +4.73] | +13.63% [+11.03, +16.30] |
| Pricing load | -0.07% [-1.26, +1.14] | +0.51% [-1.07, +2.11] | +4.02% [+2.53, +5.54] | +15.30% [+14.34, +16.27] |
| First pricing calls | -3.06% [-6.41, +0.41] | -0.43% [-2.51, +1.70] | -2.04% [-4.79, +0.80] | +12.68% [+11.05, +14.32] |
| Warmed pricing calls | +0.61% [-0.53, +1.77] | +1.89% [+0.61, +3.19] | -23.55% [-25.39, -21.67] | +9.34% [+6.72, +12.02] |
| Report load | +0.17% [-2.84, +3.28] | +1.57% [-0.76, +3.95] | -4.79% [-6.20, -3.35] | +14.36% [+11.44, +17.34] |
| Aggregation | +0.74% [-1.80, +3.34] | +1.27% [-2.62, +5.32] | -16.86% [-19.39, -14.26] | +17.95% [+15.94, +19.99] |

Percent changes use a two-sided 95% interval across paired worker means. Higher scores and lower elapsed times are better. [Comparison methods and other trials](README.md)
