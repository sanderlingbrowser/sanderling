<p align="center">
  <a href="https://sanderlingbrowser.com"><img src="docs/pictures/banner.png" alt="Sanderling: a quick little browser, 100% Rust. A small shorebird runs along the edge of the waves"></a>
</p>

<p align="center">
  <b>Not Chromium underneath. Our own JavaScript engine, our own 3D engine, and your Chromium extensions still run.</b>
</p>

<p align="center">
  <a href="../../releases"><b>Download the preview</b></a> · <a href="docs/guide.md">Guide</a> · <a href="docs/building.md">Build it</a> · <a href="../../issues/new/choose">Report a problem</a>
</p>

<p align="center">
  <a href="https://sanderlingbrowser.com">sanderlingbrowser.com</a> · <a href="https://x.com/getsanderling">X</a> · <a href="https://bsky.app/profile/sanderlingbrowser.com">Bluesky</a> · <a href="https://www.youtube.com/@SanderlingBrowser">YouTube</a>
</p>

Most new browsers are Chromium with a different coat of paint. Sanderling is not. It is 100% Rust, on the [Servo](https://servo.org/) engine, and where the parts that make a browser quick were missing or written in C++, we built our own.

> [!WARNING]
> **This is an early preview, not for banking, passwords or anything private yet.** Nobody outside the project has reviewed its security, and the sandbox for web pages is new.

![The page of the Servo project on GitHub in Sanderling, with the tabs in a list at the side](docs/pictures/browser.png)

<p align="center"><sub>GitHub, opened in Sanderling. The scripts on it run in our own JavaScript engine.</sub></p>

## Our engines

**JavaScript, in Rust.** Our engine grew from the open source [j8](https://github.com/0x00-Community/j8). It reads large scripts on several processor cores at once, turns the functions a page uses most into machine code, for WebAssembly too, and moves objects together in memory so that a page left open can give memory back. It runs GitHub, big news sites and whole ad blockers.

**WebGL, in Rust.** 3D pages draw through our own WebGL, built on [wgpu](https://wgpu.rs/): Vulkan on Windows and Linux, Metal on the Mac. While the graphics card draws one picture, the page is already preparing the next. In our tests it runs a ride through a whole 3D city.

**Ad blocking, in the engine.** Not an extension bolted on the side: requests are checked against more than 140,000 filter rules on the network's own threads, before they leave your computer.

```mermaid
flowchart LR
  page(["The web"]) --> net["<b>Our ad blocker</b><br>drops ads and trackers"]
  net --> servo["<b>Servo</b><br>layout and style"]
  servo <--> js["<b>Our JavaScript engine</b><br>machine code, in Rust"]
  ext(["Your Chromium extensions"]) <--> js
  js --> gl["<b>Our WebGL</b><br>3D, in Rust"]
  servo --> screen(["Your screen"])
  gl --> screen
```

How they work, what failed and where they are still slow: [Inside Sanderling's engines](docs/blog/README.md), a series of seven posts.

Why everything is as it is, what did not work and what is left to do: [the technical wiki](docs/wiki/Home.md), for engineers.

## Built for speed

Pages should snap on, not trickle in. So Sanderling:

- **starts fetching the next page when you press the mouse button**, not when you let go
- **shows the part you can see in one piece**, instead of letting it jump around while it loads
- **never downloads most ads and trackers**, which is the quickest way to load them
- **puts tabs to sleep** after ten minutes and brings them back where you left them

And we measure it, next to Brave and Chrome, on the same PC and the same real sites. In Speedometer 3.1, preview.28 scores [about 1.8 times as much](#benchmarks) as an early preview did a few days before. Chromium-based browsers are still well ahead. [docs/building.md](docs/building.md#measuring) says how to measure it yourself.

## Benchmarks

> [!CAUTION]
> **Take these numbers with a lot of salt.** We ran them ourselves, on our own project, and nobody outside has checked them. Each comes from a single computer and mostly from one to three runs, and some are from development builds that you cannot download. Single runs swing by 5 to 10 %, sometimes more. Benchmarks are not real browsing, and results from different tables cannot be compared. Yours will differ.

**The short version:** our JavaScript engine is much faster than Boa, another engine written in Rust. The whole browser is getting faster quickly: in Speedometer 3.1, preview.28 scores 11.6, about 1.8 times the 6.3 of an early preview on the same PC a few days before. It is still far behind Chromium-based browsers in speed.

### The browser

| Test | Sanderling | Compared with | |
|---|---|---|---|
| [Speedometer 3.1](https://github.com/WebKit/Speedometer), higher is better | 11.6 | Brave: 26 | Brave is about 2.2 times faster |
| [JetStream 3](https://github.com/WebKit/JetStream), higher is better | 17 to 22 | Chromium: 142 to 170 | Chromium is 7 to 8 times faster |
| Acid3, out of 100 | 100 | Chrome, Edge, Brave, Firefox, Safari: 96 each | Not a sign of better standards support, see below |
| Acid2 | passes | all five pass | |

<details>
<summary>How we measured, and what is wrong with it</summary>

- **Speedometer:** one Windows PC. Sanderling is preview.28, the median of three runs (11.4, 11.6 and 11.6) from the night to 1 January 2027, with ad blocking off and no extensions. The early preview's 6.3 and Brave's 26 are single runs from 28 December 2026 on the same PC, also with ad blocking off. We did not note the exact version of either. Preview.11 scored 7.8 there, the median of three runs (7.7, 7.8 and 8.8) with ad blocking on and the PC partly in use. With ad blocking on, Brave scored 23.
- **JetStream:** three development builds from 27 and 28 December 2026, one run each, next to Chromium on the same cloud machine with 4 cores and no graphics card. We have not repeated it with a released version.
- **Acid3 and Acid2:** preview.10 against Chrome 159, Edge 159, Brave (Chromium 159), Firefox 162 and Safari 27.2 on a Mac, December 2026. The web's rules have changed since Acid3 was written. The other browsers lose 4 points because they follow today's rules. We chose to follow the old ones there, so our 100 says little about how well real sites work.

</details>

### Our JavaScript engine against Boa

[Boa](https://github.com/boa-dev/boa) is an independent JavaScript engine written in Rust. This compares only the two engines, without a browser around them.

| Test | Ours | Boa 0.22.0 | |
|---|---|---|---|
| Octane, higher is better | 8,696 | 678 | Ours is 12.8 times faster |
| Octane without our machine code | 2,613 | 678 | Ours is 3.9 times faster |
| Loading 20 popular libraries, average | 14.8 ms | 158.6 ms | Ours is 10.7 times faster |
| 26 of Boa's own benchmark scripts | | | Ours is 4.6 times faster on average, **Boa is faster on 3** |
| Peak memory while loading the libraries, average | 69 MB | 53 MB | **Boa needs less** |
| Peak memory in Octane, average | | | **Boa needs about a fifth of ours** |
| [test262](https://github.com/tc39/test262), tests of the JavaScript standard passed | 99.99 % | 96.2 % | **Ours passes more** |

<details>
<summary>How we measured, and what is wrong with it</summary>

- **It is not an even match.** Our engine turns busy functions into machine code while a script runs. Boa interprets them, which keeps it small and simple. Much of the gap comes from that.
- **Versions:** the test262 row is from preview.20. All other rows are older: a development build of our engine, slightly newer than preview.11. Both were compared with Boa 0.22.0, its latest release on 29 December 2026. Boa's newest unreleased code of 28 December scored about the same in Octane (663), loaded the libraries faster (138.6 ms) and needed less memory (38 MB).
- **Machine:** one shared cloud machine, 4 cores, Linux. Both engines were built with the same Rust compiler and settings, ours with the memory allocator mimalloc, Boa with jemalloc. We raised Boa's limits on call depth and stack, because the defaults are low for some scripts.
- **Averages are geometric means.** Octane: two rounds, 15 scores from 13 tests. Two more tests are left out: Boa stopped with an error in Typescript, and took minutes for zlib. Octane was retired by Google in 2017 and is known to be a poor picture of today's web.
- **Libraries:** the median of five starts each, with a stand-in for the page instead of a real one. We left out two of 22: Plotly, which Boa could not read, and AngularJS, which our stand-in does not suit in any engine.
- **Boa's scripts:** one run each. Boa could not run a 27th. It is clearly faster at two: setting up text sorting for a language, and reading the settings of a date format.
- **test262:** measured again with preview.20, on the same 54,111 tests (commit 3bdf15a, 29 December 2026), each engine in its own test program, with none skipped. Ours passes all but one, Boa 52,058. On that one we do what Chrome does, because websites rely on it. Ours ran them without turning functions into machine code. A wrong result, a crash or a test that does not end counts as failed. Of Boa's 2,053 failures, 1,321 are in tests for features that Boa's own settings skip, many of them not implemented yet or still proposals. Boa's test program did not know two new features by name, so we added the names there. Two features that our engine passes tests for, ShadowRealm and AbstractModuleSource, are not available to web pages in Sanderling.
- **Nobody from Boa has reviewed this.** If we got something wrong, please [tell us](../../issues/new/choose) and we will correct it.

</details>

## Your Chromium extensions

Sanderling runs extensions made for Chrome, unmodified. That takes background workers, popups, content scripts kept apart from the page, and the request blocking that Chrome has taken away: **the original uBlock Origin works here.**

![The Dark Reader extension darkening a page in Sanderling, with its popup open](docs/pictures/extensions.png)

<p align="center"><sub>Dark Reader and the original uBlock Origin running side by side in Sanderling.</sub></p>

| Extension | In our tests |
|---|---|
| uBlock Origin, uBlock Origin Lite | Block requests, hide ads, popup and settings open |
| Dark Reader | Darkens pages, popup and settings work |
| Bitwarden | Logs in, opens the vault, fills in login forms |
| Privacy Badger, AdGuard | Block trackers and ads, popups open |
| Vimium, Stylus, Violentmonkey | Keyboard control, your own styles, your own scripts |

No extension is included. [You add the ones you want](docs/guide.md#extensions), and many we have not tried yet will not work.

## Features

![A new tab in Sanderling: the sites that are used most, and below them a few sanderlings running along a beach](docs/pictures/start.png)

✅ works · 🧪 works, but is new and little tried · 🔨 not there yet

| | Feature | |
|:-:|---|---|
| | **What sets it apart** | |
| 🧪 | Our own JavaScript engine | Runs real sites, with machine code for the parts a page uses most |
| 🧪 | Our own WebGL | Runs full 3D scenes |
| ✅ | Chromium extensions, unmodified | With popups, background workers, notifications and request blocking |
| 🧪 | A sandbox for web pages | On Windows, Linux and macOS, on from the start |
| | **Privacy** | |
| ✅ | Ad and tracker blocking | On from the start, with EasyList and EasyPrivacy. One click allows a site |
| 🧪 | Pop-up blocking | On from the start. Sign-in windows still open when you click |
| ✅ | Private windows | In a process of their own that has no folder to write to |
| ✅ | Local network guard | Websites cannot reach your router, printer or other devices at home |
| ✅ | History that stays yours | On your computer, searchable from the address bar by title, address or description |
| | **Every day** | |
| ✅ | Tabs at the top or at the side | Drag them, shrink the list to icons, Ctrl+Tab to the last one you used |
| ✅ | Sleeping tabs | Unused tabs give their memory back |
| ✅ | Video and sound | YouTube included |
| 🧪 | Camera, microphone, screen sharing and calls | [A page has to ask, and a sign shows while it films or listens](docs/guide.md#cameras-microphones-and-screens). New, and not yet tried with many devices and sites |
| ✅ | Moving in | Brings bookmarks, history and settings from Chrome or Brave, and sign-ins if you want |
| ✅ | Printing | With a preview of the sheets, on paper or as a PDF |
| 🧪 | PDF files | [Open in a tab](docs/guide.md#pdf-files), with search, links, contents and forms to fill in. New |
| ✅ | The basics | Bookmarks, downloads, uploads, search on the page, zoom, your tabs back after a crash |
| 🔨 | Protected video | [Open Netflix and Disney+ links in an Edge or Chrome player window](docs/guide.md#protected-video). Native playback still needs a licensed decoder |
| 🔨 | Developer tools | [F12 console, element picker and optional local chat](docs/guide.md#developer-tools-f12) |
| 🧪 | Screen readers and keyboard | [Everything works by keyboard](docs/guide.md#using-the-keyboard). Pages and the window [describe themselves to screen readers](docs/guide.md#using-a-screen-reader): new, not yet tried with each of them |
| | **For AI agents** | |
| ✅ | A browser your agent can drive | An [MCP](https://modelcontextprotocol.io/) server is built in: pages as text, clicks, forms, screenshots. No port is opened, and the agent never sees your tabs or cookies |
| 🧪 | Selenium and other test tools | `sanderling --webdriver` speaks [WebDriver](https://www.w3.org/TR/webdriver2/). Off unless you start it, only for this computer, and each session has an empty profile |
| 🧪 | Playwright and Puppeteer | `sanderling --remote-debugging-port` speaks the main parts of Chrome's DevTools protocol, for [`connectOverCDP` and `connect`](docs/guide.md#playwright-and-puppeteer). Off unless you start it, only for this computer |
| | **Systems** | |
| ✅ | Windows 10 and 11 | Where we test the most |
| 🧪 | macOS | macOS 12 or later, on Apple silicon and Intel processors |
| 🧪 | Linux | Packages for Ubuntu, Debian and Fedora |
| 🧪 | Installer and automatic updates | The installer is for Windows. Copies from it, the Mac app and the AppImage update themselves. Every update is signed |

## Install

Get it from [Releases](../../releases) and compare its SHA-256 with the one in `SHA256SUMS.txt` there.

| System | File | |
|---|---|---|
| Windows 10 and 11, 64-bit | `setup.exe` | Installs it for you alone, without an administrator, and will keep itself up to date |
| | `.zip` | Unpack the whole folder and open `sanderling.exe`. Does not update itself |
| Windows 11 on ARM | `windows-arm64-setup.exe`, `.zip` | The same two, for computers with an ARM processor |
| macOS 12 or later, Apple silicon | `macos-arm64.dmg` | Drag Sanderling to Applications. It keeps itself up to date there |
| macOS 12 or later, Intel processor | `macos-x64.dmg` | The same. In the Apple menu, About This Mac says which processor yours has |
| Ubuntu 22.04, Debian 12, Mint and later | `.deb` | `sudo apt install ./FILE.deb` |
| Fedora 36 and later | `.rpm` | `sudo dnf install ./FILE.rpm` |
| Other Linux, glibc 2.35 or later | `.AppImage` | One file that runs without installing: `chmod +x FILE.AppImage`, then open it. Keeps itself up to date |
| | `.tar.xz` | Unpack it and run `./install.sh`, which adds it to the menu |

The Windows program is signed by James Merket. It is new, so Windows may still say that it does not recognise it. For Linux on 64-bit ARM, take the files with `arm64` or `aarch64` in their names. Linux uses your system's FFmpeg for most videos. The AppImage needs FUSE, which most desktops have. Without it, take the `.tar.xz`.

## What does not work yet

- Brave and Chrome still finish loading first on most of the sites we filmed.
- Many sites look wrong or do not work, because Servo does not support all of the web yet.
- Some bot checks, such as Cloudflare Turnstile, can refuse to let you in.
- Some sites notice the ad blocker. Ads in YouTube videos are skipped, but YouTube then can hold the video back, for 5 to 15 seconds when we measured it before the first preview.
- Our JavaScript engine is slower than Firefox's on heavy pages. Large news sites take longer to load, and big 3D games run at fewer frames a second and take longer to start. One of them needed up to 3.6 GB of memory in preview.11.
- Pages run in a sandbox. Decoding video and sound, WebGL and reading what servers send have sandboxed processes of their own from preview.27 on, except for VP9 and AV1 video on Windows, if its decoders don't work there. Putting the finished page on the screen, with the driver of the graphics card, still happens outside of the sandbox. A malicious page that finds a bug there could reach your files.
- It can use a lot of memory. In preview.31, Fox News took up to about 1 GB while we scrolled, and about 680 MB shortly afterwards, on GitHub's Windows machines. One playing YouTube video took about 720 MB in preview.11.
- Many Chromium extensions do not work yet. Of the 200 most used ones, tried on Linux with preview.28, 31 did their job, 7 did it in part and 2 did not work. 38 need a program of their own on the computer, and 122 start but could not be judged, mostly because they need an account or a server that our tests cannot reach.
- Calls are new. Microsoft Teams worked in one real call. In our tests with Zoom, your own picture stayed gray. Calls do not work behind a proxy, and a shared screen has no sound.
- Protected video does not play in Sanderling itself. For Netflix and Disney+, the menu can open the page in an Edge or Chrome window, which on Windows sits in its tab.

## How it is built

| Part | What it is |
|---|---|
| Engine | Servo 0.9, with [our changes](engine/README.md) |
| JavaScript and WebAssembly | [Our own](js/README.sanderling.md), in Rust, grown from [j8](https://github.com/0x00-Community/j8) |
| WebGL | Our own, in Rust, on [wgpu](https://wgpu.rs/) |
| Encryption of connections | [Graviola](https://github.com/ctz/graviola), in Rust with proven assembly inside; on older processors [RustCrypto](https://github.com/RustCrypto) |
| Ad blocker, history search, media player, sandbox, updater, window | Our own, in Rust |

No C or C++ code is compiled into the browser. Like every Rust program, it uses the system's own libraries, such as graphics drivers and video decoders, and on Windows a small part of Microsoft's C runtime is linked in. The encryption has proven assembly inside Rust files. The AppImage for Linux starts with a small C program that opens it.

Most of the code was written by Claude, Anthropic's AI, under the direction of one person.

## Taking part

Reports of sites that break are the most useful thing right now. [CONTRIBUTING.md](CONTRIBUTING.md) says what to put in one. Please report security problems [privately](SECURITY.md).

## Why "Sanderling"?

A sanderling is the little shorebird that sprints along the edge of the waves, always a step ahead of the water. Small, quick, always running.

## License

Sanderling's own code is under the [MIT license](LICENSE). The JavaScript engine in `js/` is under the [BSD 3-Clause license](js/LICENSE). The Servo crates in `engine/`, with our changes to them, are under the [Mozilla Public License 2.0](engine/LICENSE). `vendor/surfman` is under MIT, Apache 2.0 or MPL 2.0, whichever you prefer, `vendor/accesskit_windows` under MIT or Apache 2.0, and `vendor/wayland-backend` under MIT. The filter lists have [their own license](lists/README.txt).

<p align="center"><sub>Sanderling is not part of the Servo project, and neither Servo, Brave nor Google endorses it. The extensions named here belong to their makers.</sub></p>
