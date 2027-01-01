# Verification status on Preview 28

GitHub jobs checked 2027-01-01 21:36 UTC. The worker counts include the official benchmark and the pricing and report pages. A qualified result has a complete independent replay, a passed behavior/render gate and successful unit and browser integration tests for the measured source.

| Trial | Candidate unit suites | Candidate browser integration | Behavior and renderer | Completed workers | All builds passed | Final review | Independent replay |
|---|---|---|---|---:|---|---|---|
| [PR 9 J8 changes on Preview 28](https://github.com/sanderlingbrowser/sanderling/actions/runs/53082781730) | success | success | success | 12/12 | success | success | qualified |
| [Solid-color compositor path](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083030203) | success | success | success | 12/12 | success | success | qualified |
| [Whole-program linking](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083213014) | success | success | success | 12/12 | success | success | qualified |
| [Register liveness masks](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083812350) | [success](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083742363) · [recovery success](https://github.com/sanderlingbrowser/sanderling/actions/runs/53089487032) | [failure](https://github.com/sanderlingbrowser/sanderling/actions/runs/53083742363) · [recovery success](https://github.com/sanderlingbrowser/sanderling/actions/runs/53089487032) | success | 12/12 | failure | skipped | qualified |
| [Executor profile counts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084424227) | success | success | success | 12/12 | success | success | qualified |
| [Wildcard DOM collections](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084934698) | success | success | success | 12/12 | success | success | qualified |
| [JSON member-name and string scanning](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084999609) | [success](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084940710) · [recovery success](https://github.com/sanderlingbrowser/sanderling/actions/runs/53093793100) | [in progress](https://github.com/sanderlingbrowser/sanderling/actions/runs/53084940710) · [recovery success](https://github.com/sanderlingbrowser/sanderling/actions/runs/53093793100) | success | 12/12 | failure | skipped | qualified |
| [Compiler control-flow graph reuse](https://github.com/sanderlingbrowser/sanderling/actions/runs/53086847894) | success | success | success | 12/12 | success | success | qualified |
| [Single-token DOM attributes](https://github.com/sanderlingbrowser/sanderling/actions/runs/53088383321) | success | success | success | 11/12 | success | skipped | incomplete, speed-4 cancelled |
| [Queue admission for early compilation](https://github.com/sanderlingbrowser/sanderling/actions/runs/53090626792) | success | success | success | 12/12 | success | success | qualified |
| [Guarded single-pass register allocation](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091318111) | success | success | success | 12/12 | success | success | score replayed, allocator coverage failed |
| [Prepared callee dispatch](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091341266) | success | success | success | 12/12 | success | success | qualified |
| [DOM attributes with whole-program linking](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091411225) | success | success | success | 24/24 | success | success | qualified |
| [Skip the unused depth clear on alpha-only tiles](https://github.com/sanderlingbrowser/sanderling/actions/runs/53095825052) | success | success | success | 12/12 | success | success | score replayed, hit-path pixel coverage unverified |

The original register-mask and JSON scanner workers stopped while compiling the integration harnesses. Each recovery checks the exact previously measured executable. The table links both the original and supplemental test runs. [Test steps for every source build](source-gates.csv) · [Raw job-status snapshot](jobs.json)

The first-tier allocator additionally requires the same-input machine-dataflow check on pricing, reporting and all 580 Speedometer actions. [Symbolic check, failure](https://github.com/sanderlingbrowser/sanderling/actions/runs/53095698689) · [Earlier diagnostic stopped at log collection](https://github.com/sanderlingbrowser/sanderling/actions/runs/53091494419)

All 1,731 allocation attempts fell back before the new path, including 193 on pricing, four on reports, and 1,534 on Speedometer. The measurement provides no evidence about the new allocator's correctness or performance.
