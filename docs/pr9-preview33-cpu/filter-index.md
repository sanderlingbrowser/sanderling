# Bundled filter index on Linux x64

On one GitHub-hosted Linux VM, the packaged browser loaded a small page with blocked network and cosmetic ads in 56.59 ms with its bundled filter index and 89.56 ms from the same two text lists. The index reduced elapsed load time in all 16 alternating pairs of fresh browser processes. Each visit used the same executable and left ad blocking enabled. The filesystem cache was warm. [Run and raw observations](https://github.com/sanderlingbrowser/sanderling/actions/runs/53268351440/artifacts/18452828868)

| Measure | Text lists, median | Bundled index, median | Mean paired difference |
| --- | ---: | ---: | ---: |
| Process start to page request | 66.43 ms | 66.28 ms | −1.45 ms |
| Page request to completed load | 89.56 ms | 56.59 ms | −32.37 ms |
| Process start to completed load | 156.03 ms | 122.55 ms | −33.82 ms |

The process trace observed nine parser threads on ordinary text fallback and zero with the correctly packaged index. The same image loaded when the browser was renamed or started through a symlink. The raw parser handled an edited bundled list, a newer user list, a missing source, a missing or damaged index, a different header, a deliberately altered index with a recomputed checksum, and an executable without the packaging seal. The partial list used six parser threads. A profile-aware browser session exercised the user override. [Installed-files test](https://github.com/sanderlingbrowser/sanderling/blob/6b5188568fde0cfc6aec0dcb8bd5f375ea9dc232/tools/verify_pr9_filter_image33.py)

All eleven scenarios returned the expected JavaScript values and element heights, fetched the expected scripts, and produced a byte-identical 1280 × 900 RGB frame for their respective rule sets. The fixture included a blocked script, an allowed script, visible content and a box hidden by a real EasyList selector. Editing the list hid a second box and blocked another script. [Frames and syscall receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53268351440/artifacts/18452828868)

The native packager regenerated the 2,389,304-byte index in 0.196 seconds. Compressed independently with xz at level 6, it occupied 1,199,056 bytes. The original EasyList and EasyPrivacy text files also ship. The exact packaged executable has SHA-256 `44f7b9f54f038fdd0998c0cccb664a4c1ac49f3bb114f5e5938d813193539cf6`. The index has SHA-256 `89cc579e2df2425cc6da7d765515d55cdabf1f23bf6d1cf1dcf0a61f6b2fb081`. [Source](https://github.com/sanderlingbrowser/sanderling/commit/ab78daef3f912a43a65c4b240ba32f567aae01fc) · [Packaged executable and lists](https://github.com/sanderlingbrowser/sanderling/actions/runs/53266165791/artifacts/18452189888)

The earlier two-worker study using `--allow-ads` measured the potential cost of filtering on the original pricing and report pages. It showed a substantial removable navigation cost while report aggregation itself remained slower than the published PR. The unflagged business-page study compares the packaged index with both the shipped browser and the current PR. [Filter-cost diagnostic](https://github.com/sanderlingbrowser/sanderling/actions/runs/53264145418/artifacts/18452381123) · [Unflagged pricing and reports comparison](https://github.com/sanderlingbrowser/sanderling/actions/runs/53268494511)

### Same executable with the index present or missing

Three hosted VMs each ran 12 adjacent, order-balanced pairs on each original page. Only the presence of the packaged index changed. All 144 timed visits used the same installed executable, original text lists, fresh browser processes and normal ad blocking. The returned pricing and aggregation values matched on every visit. An independent network and cosmetic check on each host observed nine raw parser workers and zero index parser workers. [Worker receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53272044582)

| Measured interval | Index effect | 95% paired host interval |
| --- | ---: | ---: |
| Pricing navigation | −10.91% | −15.97% to −5.54% |
| Pricing process start through load | −7.95% | −9.96% to −5.91% |
| First pricing call | +9.33% | −4.02% to +24.53% |
| Eight warmed pricing calls | +0.99% | −15.08% to +20.11% |
| Reports navigation | −33.88% | −43.20% to −23.03% |
| Reports process start through load | −21.03% | −27.76% to −13.67% |
| Report aggregation alone | +3.26% | −15.10% to +25.61% |

The index shortened report navigation in all 36 pairs. Each host also saw faster pricing navigation. The warmed pricing effect varied from −6.55% to +6.97% across hosts. Cold pricing ran slower on each host, with individual paired effects from +3.99% to +15.45%. Intervals use the three independent worker means of paired log ratios and Student's t with two degrees of freedom. [Host-level ratios and times](https://github.com/sanderlingbrowser/sanderling/actions/runs/53272044582/artifacts/18454863110)

## Installed package verification

The Ubuntu 24.04 host built each x64 format using the repository's writers and actual packaging tools. After extraction, each executable ran and reported its version. The executable, the packaged index and the original list files matched the inputs byte for byte. The license generator also ran on both the default x64 path and the explicit ARM64 path. The shipped ARM64 executable, staged on the x64 host, passed the release ABI check and retained SHA-256 `8325c41710d863b827a823b571647cb22d70026ebe5f8748a5fb9a2147435746`. The ARM package used its two source lists. [Extraction and ABI receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53269084947/artifacts/18454256362)

| x64 format | Extracted entry point | Package bytes |
| --- | --- | ---: |
| tar.xz | Sanderling binary in the archive directory | 58,523,632 |
| Debian | `/usr/bin/sanderling` → `/usr/lib/sanderling/sanderling` | 59,050,444 |
| RPM | `/usr/bin/sanderling` → `/usr/lib/sanderling/sanderling` | 63,497,630 |
| AppImage | `AppRun` → `usr/lib/sanderling/sanderling` | 74,742,264 |

Sanderling's release floor is glibc 2.35. The Ubuntu 24.04 x64 executable used in these format and timing checks requires glibc 2.39. On a native Ubuntu 22.04 host, integrated candidate `d36c7cf5` passed the full release packager with its documented locked profile. The packaged ELF's highest required version was `GLIBC_2.35`. It loaded the repository's article and passed all eleven installed filtering scenarios, including the full rendered frame. All four native package checksums passed. [Release compatibility and installed checks](https://github.com/sanderlingbrowser/sanderling/actions/runs/53273955358/artifacts/18457771403)

The retained Ubuntu 22.04 release tar has SHA-256 `e9079283ca055fde7d45f4c8753e3d24f7cc5ed8f8b4c8ef952d03f5447f2ccc`. Its ELF has SHA-256 `a8a612e1fdf7e1d0e9ab49257764a2e552f46947c10173618b77a2c682a85904`. Regenerating the 2,389,304-byte image with the installed executable reproduced SHA-256 `17361a73d82c566df52e9764c8eca7ba37fb56ec55b9e765161bb35ce76a6af2`. The independent Ubuntu 24.04 build of the same integrated source produced that same image digest. [Ubuntu 22.04 release tar](https://github.com/sanderlingbrowser/sanderling/actions/runs/53273955358/artifacts/18457971028) · [Ubuntu 24.04 benchmark package](https://github.com/sanderlingbrowser/sanderling/actions/runs/53269683617/artifacts/18454184293)

Using the actual release Flatpak manifest and SDK 26.08, the catalog deployment script built a signed local repository and generated its static deltas. Checking out the resulting `x86_64/preview` ref at OSTree commit `673ff88aaf2c9fe06dd50715bf922edbe6615426a5c81111c98af1ab828ab701` recovered the same ELF and index digests. The deployment script's own check verified the seal against the installed files. [Signed Flatpak export and installed-byte receipts](https://github.com/sanderlingbrowser/sanderling/actions/runs/53270336917/artifacts/18454219150)
