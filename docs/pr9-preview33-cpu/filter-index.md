# Bundled filter index on Linux x64

On one GitHub-hosted Linux VM, the packaged browser loaded a small page with blocked network and cosmetic ads in 56.59 ms with its bundled filter index and 89.56 ms from the same two text lists. The index reduced elapsed load time in all 16 alternating pairs of fresh browser processes. Each visit used the same executable and left ad blocking enabled. The filesystem cache was warm. [Run and raw observations](https://github.com/sanderlingbrowser/sanderling/actions/runs/53268351440/artifacts/18452828868)

| Measure | Text lists, median | Bundled index, median | Mean paired difference |
| --- | ---: | ---: | ---: |
| Process start to page request | 66.43 ms | 66.28 ms | −1.45 ms |
| Page request to completed load | 89.56 ms | 56.59 ms | −32.37 ms |
| Process start to completed load | 156.03 ms | 122.55 ms | −33.82 ms |

The process trace observed nine parser threads on ordinary text fallback and zero with the correctly packaged index. The same image loaded when the browser was renamed or started through a symlink. The raw parser handled an edited bundled list, a newer user list, a missing source, a missing or damaged index, a different header, a deliberately altered index with a recomputed checksum, and an executable without the packaging seal. The partial list used six parser threads. A profile-aware browser session exercised the user override. [Installed-files test](https://github.com/sanderlingbrowser/sanderling/blob/6b5188568fde0cfc6aec0dcb8bd5f375ea9dc232/tools/verify_pr9_filter_image33.py)

All eleven scenarios returned the expected JavaScript values and element heights, fetched the expected scripts, and produced a byte-identical 1280 × 900 RGB frame for their respective rule sets. The fixture included a blocked script, an allowed script, visible content and a box hidden by a real EasyList selector. Editing the list hid a second box and blocked another script. [Frames and syscall receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53268351440/artifacts/18452828868)

The native packager regenerated the 2,389,304-byte index in 0.196 seconds. Compressed independently with xz at level 6, it occupied 1,199,056 bytes. The original EasyList and EasyPrivacy text files also ship. The exact packaged executable has SHA-256 `44f7b9f54f038fdd0998c0cccb664a4c1ac49f3bb114f5e5938d813193539cf6`; the index has SHA-256 `89cc579e2df2425cc6da7d765515d55cdabf1f23bf6d1cf1dcf0a61f6b2fb081`. [Source](https://github.com/sanderlingbrowser/sanderling/commit/ab78daef3f912a43a65c4b240ba32f567aae01fc) · [Packaged executable and lists](https://github.com/sanderlingbrowser/sanderling/actions/runs/53266165791/artifacts/18452189888)

The earlier two-worker study using `--allow-ads` measured the potential cost of filtering on the original pricing and report pages. It showed a substantial removable navigation cost while report aggregation itself remained slower than the published PR. The unflagged business-page study compares the packaged index with both the shipped browser and the current PR. [Filter-cost diagnostic](https://github.com/sanderlingbrowser/sanderling/actions/runs/53264145418/artifacts/18452381123) · [Unflagged pricing and reports comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53268494511)
