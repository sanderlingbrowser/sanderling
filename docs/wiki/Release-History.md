# Release history

What each public preview brought, and what it taught. The [release notes](https://github.com/sanderlingbrowser/sanderling/releases) have all changes. Missing numbers were candidates that never came out. Times are in UTC.

| Preview | When (2026) | What it was about | What we took from it |
|---|---|---|---|
| 1 | 26 Dec, 00:33 | The first public one | |
| 2 | 26 Dec, 06:03 | A security fix, six hours later | Updates have to work from the first day on |
| 3 | 26 Dec, 21:23 | The compiler handles more of JavaScript | |
| 4 | 27 Dec, 05:47 | A crash, and security | |
| 5 | 27 Dec, 18:58 | [Sandbox](Processes-and-Sandbox.md) on Linux and macOS | Limits on open files are part of a sandbox |
| 6 | 27 Dec, 22:53 | Faster scripts | |
| 7 | 28 Dec, 00:18 | Security, robot checks | [Our own ad blocker](Ad-Blocking.md#when-blocking-breaks-things) had locked people out |
| 8 | 28 Dec, 04:04 | Dark mode, Acid tests | Old tests still find new faults |
| 9 | 28 Dec, 07:40 | [No C or C++ compiled in](One-Hundred-Percent-Rust.md), F12 console | Replacing a library goes quickly. Being as good on damaged input is the work |
| 10 | 28 Dec, 14:33 | Settings page, extensions from files, [link guesses](Page-Loading.md#before-the-click) | |
| 11 | 28 Dec, 16:36 | [Built with a record](Build-and-Releases.md#a-record-of-what-runs-often) of what runs often, own window frame | Ten percent for no line of code |
| 14 | 29 Dec, 01:04 | [Proxies](Networking-Cookies-and-Storage.md#proxies) | Our test machines were all alike |
| 15 | 29 Dec, 02:20 | [Extensions move in](Extensions.md#moving-in-from-another-browser) from Chrome and Brave, subgrid | |
| 16 | 29 Dec, 05:19 | Repairs from the first round of 100 sites, saving pages | Opening 100 sites by script finds more than using ten |
| 17 | 29 Dec, 07:56 | [Less memory](Memory-Across-the-Browser.md) | |
| 19 | 29 Dec, 17:32 | [test262](JavaScript-Conformance-and-Regular-Expressions.md), typing in large editors | It broke two sites. See 20 |
| 20 | 29 Dec, 23:14 | Repairs of both | [Following the test suite](JavaScript-Conformance-and-Regular-Expressions.md#the-one-that-fails) had broken a video player. Look beyond the first screen |
| 21 | 30 Dec, 03:29 | Pasting pictures, pages with many silent films | Slow computers are a test of their own |
| 22 | 30 Dec, 07:16 | [Tabs move between windows](Browser-Shell.md#tabs), pinned tabs | Use a real mouse in tests |
| 23 | 30 Dec, 17:27 | Saving and copying pictures and films | [Half a file isn't a file](Networking-Cookies-and-Storage.md#files-that-were-cut-off) |
| 24 | 30 Dec, 23:19 | Security, robot check boxes, small screens | First code from outside: [dcapape](https://github.com/dcapape) wrote the part for small screens, and in 22 the remembered window size |
| 25 | 31 Dec, 04:28 | [Gmail](JavaScript-Performance.md#what-a-mail-client-taught-us) settles sooner, [links to other apps](Browser-Shell.md#links-for-other-apps), [shared memory](Processes-and-Sandbox.md#pages-that-ask-to-be-alone) for pages that ask for it, security | Large apps are slow for reasons that no benchmark has |
| 26 | not published | Its changes are in 27 | |
| 27 | 31 Dec, 20:18 | [Encryption on disk](Networking-Cookies-and-Storage.md#encrypted-on-disk), [locked-in helpers](Processes-and-Sandbox.md#helpers-that-know-one-thing), [developer tools](Browser-Shell.md#developer-tools), [screen readers](Browser-Shell.md#screen-readers-and-the-keyboard), [updates on Mac and AppImage](Build-and-Releases.md#updates), [the extension store](Extensions.md#files-and-where-they-come-from), scroll bars, columns, Playwright | [Not all speed is in the engine](JavaScript-Performance.md#speed-that-isnt-in-the-engine) |
| 28 | 1 Jan, 03:00 | [Cameras, screens and calls](Media.md#cameras-microphones-and-screens), [service workers](Networking-Cookies-and-Storage.md#service-workers), [resting pages](Memory-Across-the-Browser.md), recording for extensions, text from right to left | Most of the work on hidden tabs is by [@OmerWow](https://github.com/OmerWow) |
| 29 | 1 Jan, 09:37 | [ARM](Build-and-Releases.md#what-a-second-processor-brings-up) on Windows and Linux, [pages that stay in place](Painting-and-Frame-Pacing.md#what-you-read-stays-where-it-is), [vertical writing](Web-Compatibility.md#vertical-writing), [compiled scripts on disk](JavaScript-Compiler.md#on-disk), [extensions that control pages](Extensions.md#extensions-that-control-pages) | [@Jahroots](https://github.com/Jahroots) let password managers on Linux [read a page's address](https://github.com/sanderlingbrowser/sanderling/pull/25) |
| 30 | 1 Jan, 18:32 | [View transitions](Painting-and-Frame-Pacing.md#views-that-flow-into-each-other) in and between pages, [search by right click](Browser-Shell.md#searching-from-a-page), [Global Privacy Control](Networking-Cookies-and-Storage.md#asking-not-to-be-sold), a little more [speed](JavaScript-Performance.md#speed-that-isnt-in-the-engine) | A setting that pages can see has to stay the same for as long as the page does |
| 31 | 1 Jan, 22:32 | [Intel Macs](Build-and-Releases.md#test-machines-that-allow-too-much), [lists that scroll](Web-Compatibility.md#chrome-is-the-specification) in flex columns, [reports about problems](Browser-Shell.md#telling-us-about-a-problem), [a page with what is new](Browser-Shell.md#what-is-new) | A test machine that allows more than a real one hides faults |
| 32 | 2 Jan, 01:25 | [PDF files](Browser-Shell.md#pdf-files-in-a-tab), [subtitles](Media.md#subtitles) and [a small window](Media.md#a-film-in-a-small-window), [spelling](Browser-Shell.md#spelling), [messages from sites](Networking-Cookies-and-Storage.md#messages-from-sites), [what a site may do](Networking-Cookies-and-Storage.md#what-a-site-may-do), [passkeys](Networking-Cookies-and-Storage.md#passkeys) on Linux and the Mac | A server of our own is designed by asking what it may know |
| 33 | 2 Jan, 04:14 | [Read Mode, a reading voice and a homework mode](Reading-and-Focus.md), [profiles](Browser-Shell.md#profiles), [PDF forms](Browser-Shell.md#filling-in-forms), [pasting with formats](Web-Compatibility.md#pasting-with-formats), [security](Processes-and-Sandbox.md#reviews-that-we-do-ourselves) | The guard has to ask whose thing it is, and not only who asks. [@pedrovieira](https://github.com/sanderlingbrowser/sanderling/pull/26) built AppleScript, [@fgvilches](https://github.com/sanderlingbrowser/sanderling/pull/31) mended the Option key |
| **0.2** | 2 Jan, 18:30 | [A new tab](Browser-Shell.md#the-new-tab) with [a scene of your answer](Scenes-from-Text.md) and a to-do list, [memory by site](Browser-Shell.md#memory-used-by-sites), [more of the standards](Web-Compatibility.md#new-in-the-standards), [security](Processes-and-Sandbox.md#reviews-that-we-do-ourselves), smaller [packages for the Mac](Staying-Small.md) | A heading may only claim what the picture shows. [@Jahroots](https://github.com/Jahroots) built the page with the [memory](https://github.com/sanderlingbrowser/sanderling/pull/30) of each site |
