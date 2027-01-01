# Skip the unused depth clear on alpha-only tiles

The candidate's median Speedometer 3.1 score was 7.739 across a study of 72 official sessions and 41,760 timed actions. The released browser scored 7.651 on these workers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/5b79f394de95e0f14dcaadc5301069875c3325fe) · [Hosted workers and raw receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53095825052)

| Measure | vs J8 parent | vs shipped 28 | vs shipped 27 | vs PR 9 |
|---|---:|---:|---:|---:|
| Score | -0.59% [-1.46, +0.30] | +1.01% [-1.13, +3.19] | +4.01% [+2.94, +5.10] | +11.32% [+9.74, +12.92] |
| Pricing load | -0.37% [-2.95, +2.28] | +4.48% [+2.91, +6.08] | +4.07% [-1.11, +9.52] | +15.87% [+14.15, +17.62] |
| First pricing calls | -2.86% [-8.77, +3.43] | -0.22% [-3.97, +3.68] | +0.06% [-6.96, +7.61] | +13.40% [-0.80, +29.62] |
| Warmed pricing calls | -2.19% [-8.45, +4.49] | -24.79% [-29.78, -19.46] | -4.16% [-14.36, +7.25] | +7.65% [+0.96, +14.79] |
| Report load | -1.66% [-6.90, +3.88] | -5.09% [-10.41, +0.54] | -2.12% [-3.61, -0.61] | +14.85% [+12.52, +17.22] |
| Aggregation | -0.95% [-7.54, +6.11] | -16.66% [-20.85, -12.26] | -15.49% [-19.88, -10.85] | +17.76% [+5.13, +31.90] |

Percent changes use a two-sided 95% interval across paired worker means. Higher scores and lower elapsed times are better. [Comparison methods and other trials](README.md)

The parents and candidate produced byte-identical JPEGs, decoded RGB and DOM snapshots across 18 scenes. A separate tracing run observed 527 skipped depth writes across 160 timed phases in 13 suites. None of the seven depth scenes or the three color probes triggered the skip under tracing. Pixel equivalence for frames that reached the changed path remains unverified. [Scene captures](https://github.com/sanderlingbrowser/sanderling/actions/runs/53093249765) · [Action coverage](https://github.com/sanderlingbrowser/sanderling/actions/runs/53093249453)
