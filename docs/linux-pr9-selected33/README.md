# Selected pricing and report changes on Preview 33

Commit `5c91c81605473a7e04cefaab649ec891e25ad4b3` combines the sealed Linux filter index, weak enumeration counts, literal type comparisons and pricing compiler changes. This run compares the published Preview 33, PR 9 at `5ad30645`, stock main at `cd9c1dce` and the direct integrated parent `d36c7cf5`. The historical Preview 25 executable supplies the matching functional control for PR 9. [GitHub Actions run](https://github.com/sanderlingbrowser/sanderling/actions/runs/53286607774)

| Measurement | PR 9 | Shipped Preview 33 | Stock main | Direct parent |
| --- | ---: | ---: | ---: | ---: |
| Pricing page | −13.45% [−15.22, −11.64] | −25.14% [−26.82, −23.41] | −23.35% [−24.73, −21.94] | −3.15% [−5.43, −0.82] |
| Cold pricing calls | +0.75% [−1.65, +3.20] | −9.75% [−11.55, −7.92] | −11.17% [−13.89, −8.36] | −2.99% [−4.53, −1.42] |
| Warmed pricing calls | +4.85% [+0.28, +9.63] | −3.24% [−7.32, +1.03] | −2.08% [−6.88, +2.96] | −5.11% [−10.71, +0.85] |
| Reports page | −28.00% [−30.72, −25.17] | −36.41% [−39.34, −33.33] | −36.68% [−39.77, −33.44] | +0.52% [−2.80, +3.95] |
| Report aggregation | +20.19% [+16.79, +23.68] | −0.54% [−3.76, +2.79] | −2.02% [−5.31, +1.39] | +0.77% [−2.15, +3.79] |
| Speedometer score | +28.35% [+26.44, +30.29] | −0.33% [−2.16, +1.53] | +0.25% [−1.65, +2.18] | −0.19% [−1.76, +1.40] |

Values are percent differences for the selected binary with two-sided 95% intervals across independent host means. Lower times and higher scores are faster. Two balanced rotations ran 144 official sessions on 12 GitHub-hosted Ubuntu VMs, replaying 83,520 actions. Six additional hosts per page recorded 2,160 fresh pricing visits and 1,440 report visits.

The package checks bind both sealed executables and filter images to the original bundled text. The source-matched JavaScript, DOM, geometry and rendered-pixel checks ran on the same binaries used for timing. The six business-page hosts per workload retained the original prices and aggregation results. The original source tests or their archived-binary recoveries passed for all three modern source builds. The hosted summary attaches test counts, revision and executable hashes, sealed filter identities and the original GitHub artifact digests. [Verified suite receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53286607774/artifacts/18468641965)

The `suites/` directory contains the original GitHub test-log archives for stock main, the direct parent and the selected package. The `suites/checksums.sha256` manifest matches their GitHub artifact digests.

All 25 measurement and parity ZIPs are byte-for-byte GitHub originals. `summary.json` records source revisions, official release inputs and executable digests, both filter image hashes and the full paired effects. `artifacts.json` contains GitHub's archive IDs and digests. The selected Linux package came from [build 53284230135](https://github.com/sanderlingbrowser/sanderling/actions/runs/53284230135).

From the benchmark harness repository root, the following commands verify the saved digests and recompute the paired measurements offline.

```sh
(cd docs/linux-pr9-selected33 && sha256sum -c measurements.sha256)
(cd docs/linux-pr9-selected33/suites && sha256sum -c checksums.sha256)
python3 tools/review_release_variants.py docs/linux-pr9-selected33 linux-pr9-selected33 replay.json --workflow docs/linux-pr9-selected33
```
