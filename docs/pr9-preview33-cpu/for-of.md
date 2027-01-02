# Direct iterator stepping in the original report

The staged compiler change in `501baccf` emits a direct exhaustion branch for ordinary synchronous `for…of`. The original report’s `add` loops over five flags for each of 6,000 validated records. Its eager and lazy bodies both shrank from 113 instructions to 111. In the interpreter, `add` dispatched 942,024 instructions, down from 1,044,024. It executed 72,000 fewer conditional jumps and 30,000 fewer unconditional jumps. Counts for every other opcode matched. Both builds entered and returned from the iterator loop 6,000 times and executed 36,000 iterator steps. Debugger-mode dumps matched byte for byte, including statement positions, locals and exception handlers. [Source](https://github.com/sanderlingbrowser/sanderling/commit/501baccf91a17ee2a180b2bfbdbdfe0ddc2c00f0) · [Counted dispatches and both bytecode dumps](https://github.com/sanderlingbrowser/sanderling/actions/runs/53283440206)

The independent Node 24 check covered synchronous and asynchronous closing. On the six actual browser builds, the focused script and the other JavaScript checks produced identical answers. The changed executable matched its parent and Preview 33 on the 59 geometry values and the rendered image. [Node reference](https://github.com/sanderlingbrowser/sanderling/actions/runs/53284118121) · [Browser answers and frames](https://github.com/sanderlingbrowser/sanderling/actions/runs/53282863417/artifacts/18460793374)

Three GitHub-hosted VMs measured each original page using six normal browser binaries in rotating order. The pricing page contributed 1,080 fresh visits and reports contributed 720. Percentages compare elapsed time, so a negative value means faster. The 95% intervals use paired log ratios averaged within each worker and Student’s t across the three independent workers. [Original page timings](https://github.com/sanderlingbrowser/sanderling/actions/runs/53282863417)

| Original measure | Direct parent `4718ab0c` | Shipped Preview 33 | Previous PR `5ad30645` |
| --- | ---: | ---: | ---: |
| Report aggregation | −3.25% [−6.64%, +0.25%] | −1.53% [−8.76%, +6.27%] | +19.58% [+12.71%, +26.86%] |
| Reports navigation | −3.83% [−9.62%, +2.34%] | −4.27% [−9.05%, +0.77%] | +10.80% [+6.62%, +15.15%] |
| First pricing call | −1.28% [−4.62%, +2.18%] | −2.36% [−11.21%, +7.36%] | +14.67% [+1.05%, +30.14%] |
| Eight warmed pricing calls | −0.74% [−7.32%, +6.31%] | −0.55% [−9.28%, +9.02%] | +5.79% [+1.80%, +9.93%] |
| Pricing navigation | +1.37% [−0.44%, +3.21%] | −2.90% [−10.35%, +5.16%] | +11.31% [+8.25%, +14.46%] |

A separate three-worker study measured the same original report plus three streamed pages, each with 6,000 rows. The source, input hashes and validation totals matched the earlier diverse-input study. Each host completed twelve paired rotations per page across the candidate, parent and previous PR. All 432 page results passed. [Independent raw results](https://github.com/sanderlingbrowser/sanderling/actions/runs/53288785084) · [Paired intervals and host medians](https://github.com/sanderlingbrowser/sanderling/actions/runs/53288785084/artifacts/18462327648)

| Input | Aggregation vs direct parent | Aggregation vs previous PR | Navigation vs direct parent |
| --- | ---: | ---: | ---: |
| Original report | +1.20% [−8.09%, +11.43%] | +26.14% [+21.44%, +31.03%] | −1.91% [−4.85%, +1.13%] |
| 30 repeated records | −2.40% [−10.04%, +5.89%] | +21.97% [+16.78%, +27.40%] | +0.09% [−5.77%, +6.31%] |
| 6,000 distinct spellings | −4.02% [−18.09%, +12.46%] | +20.73% [−0.87%, +47.03%] | −2.01% [−9.25%, +5.82%] |
| 5,403 varied records | −1.91% [−15.01%, +13.20%] | +23.54% [+15.86%, +31.73%] | +0.25% [−10.59%, +12.42%] |

Keep the change on its experimental branch. The original page’s possible aggregation gain did not repeat across independent workers. On distinct spellings, one host measured a 10.8% gain and the other two each measured less than 1%.
