# Repeated comparisons of unchanged browsers

Each of 11 fully reviewed screening studies measured the same three Linux executables on its own set of GitHub workers. These comparisons pool the within-worker log ratios from every qualifying screen, with equal weight per worker. The separately preregistered confirmation is excluded. Higher Speedometer scores and lower page times are better.

| Measure | Workers | J8 parent vs shipped 28 | J8 parent vs current PR | Shipped 28 vs current PR |
|---|---:|---:|---:|---:|
| Score | 66 | +1.63% [+1.19, +2.08] | +12.81% [+12.25, +13.37] | +11.00% [+10.46, +11.54] |
| Pricing load | 33 | +4.51% [+3.93, +5.09] | +15.57% [+14.98, +16.16] | +10.59% [+10.21, +10.97] |
| First pricing calls | 33 | +1.65% [+0.84, +2.47] | +14.03% [+12.41, +15.68] | +12.18% [+10.82, +13.56] |
| Warmed pricing calls | 33 | -23.30% [-24.20, -22.40] | +9.76% [+8.93, +10.60] | +43.11% [+41.64, +44.60] |
| Report load | 33 | -4.06% [-5.01, -3.11] | +15.26% [+14.41, +16.12] | +20.14% [+19.29, +21.00] |
| Aggregation | 33 | -16.46% [-17.30, -15.60] | +17.83% [+16.60, +19.08] | +41.05% [+39.55, +42.56] |

Each interval uses a two-sided Student t critical value. The analysis checks that all hosted runner IDs are distinct across studies. The three executable SHA-256 values were identical across every included screen. [Pooled estimates](fixed-controls.csv) · [Individual studies](README.md)

| Browser | Executable SHA-256 |
|---|---|
| Preview 28 J8 parent | `7b357831d83c37ea858d904068025df745ce3e26e93e7996887e7bb3c04a4151` |
| Published Preview 28 | `920a8ac6790b9c375264f71034b5a39055fabf53998620b1186f89468f1c308e` |
| PR 9 head | `3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6` |

GitHub hosts the raw results for [run 53082781730](https://github.com/sanderlingbrowser/sanderling/actions/runs/53082781730), [run 53083030203](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083030203), [run 53083213014](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083213014), [run 53083812350](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083812350), [run 53084424227](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084424227), [run 53084934698](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084934698), [run 53084999609](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084999609), [run 53086847894](https://github.com/sanderlingbrowser/sanderling/actions/runs/53086847894), [run 53090626792](https://github.com/sanderlingbrowser/sanderling/actions/runs/53090626792), [run 53091341266](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091341266), [run 53095825052](https://github.com/sanderlingbrowser/sanderling/actions/runs/53095825052).
