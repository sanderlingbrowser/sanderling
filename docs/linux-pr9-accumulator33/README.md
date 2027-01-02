# Pricing accumulator updates on Preview 33

Sanderling commit `3334d2d841590006072028e72b0426dfcb011815` writes eligible local accumulator updates to their destination registers. The original 128 pricing loops compile to 15 instructions and 10 registers apiece. Eager and deferred compilation produced the same reduction, and the debugger emitted the same instructions as the parent. [Compiler comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53277557307/artifacts/18457841472)

| Reference | Warmed pricing time | 95% interval |
| --- | ---: | ---: |
| Direct parent 90cb653c | −3.33% | −4.30% to −2.35% |
| Earlier arithmetic revision d4270d57 | −6.53% | −8.46% to −4.55% |
| Shipped Preview 33 | −9.84% | −12.89% to −6.69% |
| Stock main cd9c1dce | −8.02% | −14.77% to −0.72% |
| PR 9 at 5ad30645 | −0.60% | −9.66% to +9.35% |

Three GitHub-hosted Ubuntu VMs ran each page with shuffled, paired browser visits. Seven executables completed 1,260 pricing visits and 840 report visits. The intervals use the three independent host means per page. The original report aggregation time vs 90cb changed by −0.40% (−3.39% to +2.69%). [Original run](https://github.com/sanderlingbrowser/sanderling/actions/runs/53277614385)

The seven original ZIP files contain the unmodified GitHub records. `summary.json` includes every comparison, native executable hashes, source revisions, suite counts and the verified artifact identities. From the harness repository root, these commands replay the original page measurements and the source-matched geometry, pixel and JavaScript checks.

```sh
python3 tools/review_release_variants.py docs/linux-pr9-accumulator33 linux-pr9-regupdate33 replay.json --workflow docs/linux-pr9-accumulator33
(cd docs/linux-pr9-accumulator33 && sha256sum -c measurements.sha256)
```
