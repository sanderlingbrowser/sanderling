<p align="center">
  <a href="https://sanderlingbrowser.com"><img src="docs/pictures/banner.png" alt="Sanderling: a quick little browser, built in Rust. A small shorebird runs along the edge of the waves"></a>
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

Most new browsers are Chromium with a different coat of paint. Sanderling is not. It is built in Rust, on the [Servo](https://servo.org/) engine, and where the parts that make a browser quick were missing or written in C++, we built our own.

> [!WARNING]
> **This is an early preview, not for banking, passwords or anything private yet.** Nobody outside the project has reviewed its security, and only the Windows version has a sandbox for web pages so far.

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

## Built for speed

Pages should snap on, not trickle in. So Sanderling:

- **starts fetching the next page when you press the mouse button**, not when you let go
- **shows the part you can see in one piece**, instead of letting it jump around while it loads
- **never downloads most ads and trackers**, which is the quickest way to load them
- **puts tabs to sleep** after ten minutes and brings them back where you left them

And we measure it, next to Brave and Chrome, on the same PC and the same real sites. [docs/building.md](docs/building.md#measuring) says how to measure it yourself.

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
| 🧪 | A sandbox for web pages | On Windows, on from the start. Not on macOS and Linux yet |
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
| ✅ | Moving in | Brings bookmarks, history and settings from Chrome or Brave, and sign-ins if you want |
| ✅ | Printing and PDF | With a preview of the sheets |
| ✅ | The basics | Bookmarks, downloads, uploads, search on the page, zoom, your tabs back after a crash |
| 🔨 | Protected video | Netflix and others need a licensed decoder |
| 🔨 | Developer tools | Not started |
| | **For AI agents** | |
| ✅ | A browser your agent can drive | An [MCP](https://modelcontextprotocol.io/) server is built in: pages as text, clicks, forms, screenshots. No port is opened, and the agent never sees your tabs or cookies |
| | **Systems** | |
| ✅ | Windows 10 and 11 | Where we test the most |
| 🧪 | macOS | macOS 12 or later, on Apple silicon |
| 🧪 | Linux | Packages for Ubuntu, Debian and Fedora |
| 🧪 | Installer and automatic updates | The installer is for Windows. Updates start soon after this release, and every one is signed |

## Install

Get it from [Releases](../../releases) and compare its SHA-256 with the one in `SHA256SUMS.txt` there.

| System | File | |
|---|---|---|
| Windows 10 and 11, 64-bit | `setup.exe` | Installs it for you alone, without an administrator, and will keep itself up to date |
| | `.zip` | Unpack the whole folder and open `sanderling.exe`. Does not update itself |
| macOS 12 or later, Apple silicon | `.dmg` | Drag Sanderling to Applications |
| Ubuntu 22.04, Debian 12, Mint and later | `.deb` | `sudo apt install ./FILE.deb` |
| Fedora 36 and later | `.rpm` | `sudo dnf install ./FILE.rpm` |
| Other Linux, glibc 2.35 or later | `.tar.xz` | Unpack it and run `./install.sh` |

The Windows program is not signed, so Windows may say that it does not recognise it. Linux needs a 64-bit Intel or AMD processor, and uses your system's FFmpeg for most videos.

## What does not work yet

- Brave and Chrome still finish loading first on most of the sites we filmed.
- Many sites look wrong or do not work, because Servo does not support all of the web yet.
- Some bot checks, such as Cloudflare Turnstile, can refuse to let you in.
- Some sites notice the ad blocker. Ads in YouTube videos are skipped, but YouTube then holds the video back, often for 5 to 15 seconds.
- Our JavaScript engine is slower than Firefox's on heavy pages. Large news sites take longer to load, and big 3D games run at fewer frames a second, take longer to start and can need more than 4 GB of memory.
- On Windows, pages run in a sandbox, but drawing and video still happen outside of it. On macOS and Linux there is no sandbox yet, so a malicious page that finds a bug could reach your files.
- A tab can keep more than 2 GB of memory after several YouTube videos. Closing the browser gives it back.

## How it is built

| Part | What it is |
|---|---|
| Engine | Servo 0.9, with [our changes](engine/README.md) |
| JavaScript and WebAssembly | [Our own](js/README.sanderling.md), in Rust, grown from [j8](https://github.com/0x00-Community/j8) |
| WebGL | Our own, in Rust, on [wgpu](https://wgpu.rs/) |
| Ad blocker, history search, media player, sandbox, updater, window | Our own, in Rust |

Some C and C++ libraries remain, such as SQLite and ANGLE's shader compiler. We are replacing them with Rust.

Most of the code was written by Claude, Anthropic's AI, under the direction of one person.

## Taking part

Reports of sites that break are the most useful thing right now. [CONTRIBUTING.md](CONTRIBUTING.md) says what to put in one. Please report security problems [privately](SECURITY.md).

## Why "Sanderling"?

A sanderling is the little shorebird that sprints along the edge of the waves, always a step ahead of the water. Small, quick, always running.

## License

Sanderling's own code is under the [MIT license](LICENSE). The JavaScript engine in `js/` is under the [BSD 3-Clause license](js/LICENSE). The Servo crates in `engine/`, with our changes to them, are under the [Mozilla Public License 2.0](engine/LICENSE). `vendor/surfman` is under MIT, Apache 2.0 or MPL 2.0, whichever you prefer, and `vendor/freetype-sys` under MIT. The filter lists have [their own license](lists/README.txt).

<p align="center"><sub>Sanderling is not part of the Servo project, and neither Servo, Brave nor Google endorses it. The extensions named here belong to their makers.</sub></p>
