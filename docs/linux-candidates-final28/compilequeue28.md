# Queue admission for early compilation

The candidate's median Speedometer 3.1 score was 6.928 across a study of 72 official sessions and 41,760 timed actions. The released browser scored 7.045 on these workers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/8e1277d578c6b3582c175caa596ddd91563a54b8) · [Hosted workers and raw receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53090626792)

| Measure | vs J8 parent | vs shipped 28 | vs shipped 27 | vs PR 9 |
|---|---:|---:|---:|---:|
| Score | -0.21% [-2.52, +2.16] | +1.04% [-0.98, +3.11] | +4.67% [+3.76, +5.59] | +12.55% [+10.52, +14.62] |
| Pricing load | +7.01% [+2.55, +11.67] | +11.65% [+10.30, +13.01] | +11.05% [+2.97, +19.76] | +23.42% [+20.53, +26.39] |
| First pricing calls | -1.43% [-9.18, +6.99] | +1.99% [-2.54, +6.74] | +0.83% [-3.12, +4.93] | +11.01% [+2.76, +19.93] |
| Warmed pricing calls | +32.75% [+10.23, +59.88] | -0.73% [-21.78, +25.98] | +35.94% [+15.66, +59.78] | +46.06% [+16.11, +83.73] |
| Report load | -1.71% [-5.48, +2.23] | -4.23% [-8.18, -0.11] | -2.02% [-11.21, +8.12] | +14.07% [+11.50, +16.69] |
| Aggregation | +0.54% [-4.31, +5.64] | -15.98% [-23.39, -7.86] | -15.48% [-29.69, +1.59] | +19.13% [+6.94, +32.69] |

Percent changes use a two-sided 95% interval across paired worker means. Higher scores and lower elapsed times are better. [Comparison methods and other trials](README.md)
