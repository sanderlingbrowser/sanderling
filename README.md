<p align="center">
  <a href="https://sanderlingbrowser.com"><img src="docs/pictures/banner.png" alt="Sanderling: a quick little browser, 100% Rust. A small shorebird runs along the edge of the waves"></a>
</p>

<p align="center">
  <b>Not Chromium underneath. Our own JavaScript engine, our own WebGL, and your Chromium extensions still run.</b>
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

<p align="center">
  <a href="https://youtu.be/UCg8Ro8ljn8"><img src="docs/pictures/0.2/film.jpg" width="720" alt="Watch the film about Sanderling 0.2, 58 seconds"></a><br>
  <sub><a href="https://youtu.be/UCg8Ro8ljn8">Watch Sanderling 0.2 in 58 seconds</a></sub>
</p>

![The page of the Servo project on GitHub in Sanderling 0.2](docs/pictures/0.2/browser.webp)

<p align="center"><sub>GitHub, opened in Sanderling. The scripts on it run in our own JavaScript engine.</sub></p>

## Built for speed

Pages should snap on, not trickle in. So Sanderling:

- **starts fetching the next page when you press the mouse button**, not when you let go
- **shows the part you can see in one piece**, instead of letting it jump around while it loads
- **never downloads most ads and trackers**, which is the quickest way to load them
- **puts tabs to sleep** and brings them back where you left them

Chromium-based browsers are still ahead in most benchmarks. [Our numbers](#benchmarks) say by how much, and how we measured.

## Our engines

**JavaScript, in Rust.** It reads large scripts on several processor cores at once, turns the functions a page uses most into machine code, and passes 100 %\* of JavaScript's [standard tests](https://github.com/tc39/test262). It grew from the open source [j8](https://github.com/0x00-Community/j8).

**WebGL, in Rust.** 3D pages draw through our own WebGL, built on [wgpu](https://wgpu.rs/): Vulkan on Windows and Linux, Metal on the Mac.

**Ad blocking, in the engine.** Requests are checked against more than 140,000 filter rules before they leave your computer.

How they work, what failed and where they are still slow: [the blog series](docs/blog/README.md) and [the technical wiki](docs/wiki/Home.md).

<sub>\* 54,110 of 54,111. On the last one we do what Chrome does on purpose, because websites break otherwise.</sub>

## AI that stays on your computer

**Its AI runs on your computer.** No account and no key. What you tell its AI stays there. Small models read aloud, understand what you are working on and look after your new tab. Listen Mode and Focus Mode fetch theirs once, when you first use them.

## Made for reading and thinking

**Read Mode.** One click turns a cluttered article into a book. It keeps your place, also after a restart.

| Before | After |
|---|---|
| ![A page with ads and menus around its story](docs/pictures/0.2/before.webp) | ![The same story in Read Mode, set in two pages like a book](docs/pictures/0.2/read-mode.webp) |

**Listen Mode.** A natural voice reads the story to you, marks the sentence and turns the pages. It reads English, and it runs on your computer. You can choose between five voices.

**Focus Mode.** Say what you are working on. When a page looks like something else, Sanderling asks you kindly. Nothing is blocked.

![Focus Mode asks "Is this for your work?" about a page with a game, while the work is a history essay](docs/pictures/0.2/focus-mode.webp)

<p align="center"><sub>Read Mode and Focus Mode in Sanderling 0.2, on test pages of our own.</sub></p>

## Your Chromium extensions

Sanderling runs extensions made for Chrome, unmodified. That takes background workers, popups, content scripts kept apart from the page, and the request blocking that Chrome has taken away: **the original uBlock Origin works here.**

![The Dark Reader extension darkening a page in Sanderling, with its popup open](docs/pictures/0.2/extensions.webp)

<p align="center"><sub>Dark Reader and the original uBlock Origin running side by side in Sanderling.</sub></p>

| Extension | In our tests |
|---|---|
| uBlock Origin, uBlock Origin Lite | Block requests, hide ads, popup and settings open |
| Dark Reader | Darkens pages, popup and settings work |
| Bitwarden | Logs in, opens the vault, fills in login forms |
| Privacy Badger, AdGuard | Block trackers and ads, popups open |
| Vimium, Stylus, Violentmonkey | Keyboard control, your own styles, your own scripts |

No extension is included. [You add the ones you want](docs/guide.md#extensions), and many we have not tried yet will not work.

## Set up around you

**One question instead of a tour.** Say in your own words what would make the web better for you. Sanderling suggests a few settings, and you pick.

![The welcome page asks "What would make the web better for you?"](docs/pictures/0.2/welcome-question.webp)

**A new tab that feels alive.** It greets you by name, asks how you are and makes a scene of your answer. Or press the small orb and say where you prefer to work. Your words never leave your computer and are not saved. "Not now" keeps it quiet until tomorrow.

**Your main focus today.** The new tab has a small to-do list. Drag to-dos into order and tick them off.

| "In a sunny meadow full of flowers" | Your main focus today |
|---|---|
| ![A new tab with a garden in bloom, and the words "Good morning, Robin. Your garden, in full bloom"](docs/pictures/0.2/garden.webp) | ![The same new tab with a short to-do list](docs/pictures/0.2/to-do.webp) |

<img align="right" width="190" src="docs/pictures/0.2/profiles.webp" alt="The list of profiles: Main, Family, Homework and Work">

**Profiles.** Keep work, home and family apart, each with its own tabs, history, sign-ins and a small avatar. They keep things apart, but they are no lock: whoever uses your account on the computer can open all of them.

**A bird for company, if you want one.** Off until you turn it on.

<br clear="right">

## Features

✅ works · 🧪 works, but is new and little tried · 🔨 not there yet

| | Feature | |
|:-:|---|---|
| | **What sets it apart** | |
| 🧪 | Our own JavaScript engine | Runs real sites, with machine code for the parts a page uses most |
| 🧪 | Our own WebGL | Runs full 3D scenes |
| ✅ | Chromium extensions, unmodified | With popups, background workers, notifications and request blocking |
| 🧪 | A sandbox for web pages | On Windows, Linux and macOS, on from the start |
| | **Reading and thinking** | |
| 🧪 | Read Mode | Opens a story like a book (F9), with letters, paper and width as you like them |
| 🧪 | Listen Mode | Reads stories and selected text to you, on your computer. English only |
| 🧪 | Focus Mode | You type or say what you work on. It asks about pages that don't seem to fit, and blocks nothing |
| 🧪 | New tab | A scene made from your words, and a to-do list. Both can be left alone |
| | **Privacy** | |
| ✅ | Ad and tracker blocking | On from the start, with EasyList and EasyPrivacy. One click allows a site |
| 🧪 | Pop-up blocking | On from the start. Sign-in windows still open when you click |
| ✅ | Private windows | In a process of their own that has no folder to write to |
| ✅ | Local network guard | Websites cannot reach your router, printer or other devices at home |
| ✅ | History that stays yours | On your computer, searchable from the address bar by title, address or description |
| | **Every day** | |
| ✅ | Tabs at the top or at the side | Drag them, shrink the list to icons, Ctrl+Tab to the last one you used |
| 🧪 | Profiles | Several browsers in one, for work, home or family |
| ✅ | Memory by site | Shows what each open site takes, with buttons to go to its tab, put it to sleep or close it |
| ✅ | Sleeping tabs | Unused tabs give their memory back |
| ✅ | Video and sound | YouTube included |
| 🧪 | Camera, microphone, screen sharing and calls | [A page has to ask, and a sign shows while it films or listens](docs/guide.md#cameras-microphones-and-screens). New, and not yet tried with many devices and sites |
| ✅ | Moving in | Brings bookmarks, history and settings from Chrome or Brave, and sign-ins if you want |
| ✅ | Printing | With a preview of the sheets, on paper or as a PDF |
| 🧪 | PDF files | [Open in a tab](docs/guide.md#pdf-files), with search, links, contents and forms to fill in |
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

## Benchmarks

> [!CAUTION]
> **Take these numbers with a lot of salt.** We ran them ourselves, on our own project, and nobody outside has checked them. Each comes from a single computer and mostly from one to three runs, and some are from development builds that you cannot download. Single runs swing by 5 to 10 %, sometimes more. Benchmarks are not real browsing, and results from different tables cannot be compared. Yours will differ.

**The short version:** our JavaScript engine is much faster than Boa, another engine written in Rust. In the browser tests, Chromium-based browsers are still far ahead.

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
| [test262](https://github.com/tc39/test262), tests of the JavaScript standard passed | 100 %\* | 96.2 % | **Ours passes more** |

<details>
<summary>How we measured, and what is wrong with it</summary>

- **It is not an even match.** Our engine turns busy functions into machine code while a script runs. Boa interprets them, which keeps it small and simple. Much of the gap comes from that.
- **Versions:** the test262 row has Boa's result from 29 December 2026 and ours from 0.2.0. All other rows are older: a development build of our engine, slightly newer than preview.11. Both were compared with Boa 0.22.0, its latest release on 29 December 2026. Boa's newest unreleased code of 28 December scored about the same in Octane (663), loaded the libraries faster (138.6 ms) and needed less memory (38 MB).
- **Machine:** one shared cloud machine, 4 cores, Linux. Both engines were built with the same Rust compiler and settings, ours with the memory allocator mimalloc, Boa with jemalloc. We raised Boa's limits on call depth and stack, because the defaults are low for some scripts.
- **Averages are geometric means.** Octane: two rounds, 15 scores from 13 tests. Two more tests are left out: Boa stopped with an error in Typescript, and took minutes for zlib. Octane was retired by Google in 2017 and is known to be a poor picture of today's web.
- **Libraries:** the median of five starts each, with a stand-in for the page instead of a real one. We left out two of 22: Plotly, which Boa could not read, and AngularJS, which our stand-in does not suit in any engine.
- **Boa's scripts:** one run each. Boa could not run a 27th. It is clearly faster at two: setting up text sorting for a language, and reading the settings of a date format.
- **test262:** ours measured with 0.2.0 on 2 January 2027, Boa on 29 December 2026, on the same 54,111 tests (commit 3bdf15a), each engine in its own test program, with none skipped. Ours passes all but one, Boa 52,058. On that one we do what Chrome does, because websites rely on it. Ours ran them without turning functions into machine code. A wrong result, a crash or a test that does not end counts as failed. Of Boa's 2,053 failures, 1,321 are in tests for features that Boa's own settings skip, many of them not implemented yet or still proposals. Boa's test program did not know two new features by name, so we added the names there. Two features that our engine passes tests for, ShadowRealm and AbstractModuleSource, are not available to web pages in Sanderling.
- **Nobody from Boa has reviewed this.** If we got something wrong, please [tell us](../../issues/new/choose) and we will correct it.

</details>

\* 54,110 of 54,111. On the last one we do what Chrome does on purpose, because websites break otherwise.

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
- The new tab's scene needs memory while it is made: on a Windows PC with a graphics card, Sanderling took about 525 MB for some seconds after the start, and about 200 MB once the scene was there. In one of 44 starts it took 1.7 GB and kept most of it for as long as we watched. We don't know why yet. If yours stays that high, start Sanderling again, or turn the scene off in Settings.
- Many Chromium extensions do not work yet. Of the 200 most used ones, tried on Linux with preview.28, 31 did their job, 7 did it in part and 2 did not work. 38 need a program of their own on the computer, and 122 start but could not be judged, mostly because they need an account or a server that our tests cannot reach.
- Calls are new. In preview.30, Google Meet stopped right after joining. 0.2 has a repair that we have not been able to try in a real call. Microsoft Teams worked in one real call. In our tests with Zoom, your own picture stayed gray. Calls do not work behind a proxy, and a shared screen has no sound.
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

## Thank you

The AI in Sanderling stands on small models that others made and share:

- **Listen Mode:** [Phonon](https://huggingface.co/gradium/phonon-31m-en) and its voices, by Gradium (Apache 2.0)
- **Focus Mode:** [bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5), by BAAI (MIT), and [Moonshine Base](https://huggingface.co/UsefulSensors/moonshine-base) for the microphone, by Moonshine AI (MIT)
- **New tab:** [potion-base-2M](https://huggingface.co/minishlab/potion-base-2M), by The Minish Lab (MIT), trained further on [GoEmotions](https://github.com/google-research/google-research/tree/master/goemotions), by Google
- **Avatars:**
  - [MiniT2I](https://github.com/PeppaKing8/minit2i-jax), by Xianbang Wang, Hanhong Zhao, Yiyang Lu, Kangyang Zhou, Linrui Ma and Kaiming He, in the [compact version](https://huggingface.co/lox9973/MiniT2I-B-16-MF-compact) by lox9973, with [FLAN-T5](https://huggingface.co/google/flan-t5-small) by Google
  - [TripoSR](https://huggingface.co/stabilityai/TripoSR), by Stability AI and Tripo AI (MIT), with [DINO](https://huggingface.co/facebook/dino-vitb16) by Meta (Apache 2.0)
  - [nsfw-image-detection-384](https://huggingface.co/Marqo/nsfw-image-detection-384), by Marqo (Apache 2.0)
  - [TinyCLIP](https://huggingface.co/wkcn/TinyCLIP-ViT-8M-16-Text-3M-YFCC15M), by Microsoft (MIT)

None of them endorses Sanderling. If one of these is yours and something is not right, please [tell us](https://github.com/sanderlingbrowser/sanderling/issues/new/choose).

## License

Sanderling's own code is under the [MIT license](LICENSE). The JavaScript engine in `js/` is under the [BSD 3-Clause license](js/LICENSE). The Servo crates in `engine/`, with our changes to them, are under the [Mozilla Public License 2.0](engine/LICENSE). `vendor/surfman` is under MIT, Apache 2.0 or MPL 2.0, whichever you prefer, `vendor/accesskit_windows` under MIT or Apache 2.0, and `vendor/wayland-backend` under MIT. The filter lists have [their own license](lists/README.txt).

<p align="center"><sub>Sanderling is not part of the Servo project, and neither Servo, Brave nor Google endorses it. The extensions named here belong to their makers.</sub></p>
