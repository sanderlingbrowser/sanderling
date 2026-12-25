<p align="center">
  <a href="https://sanderlingbrowser.com"><img src="pictures/banner.png" alt="Sanderling: a quick little browser, built in Rust. A small shorebird runs along the edge of the waves"></a>
</p>

<p align="center">
  <b>Not Chromium underneath. Our own JavaScript engine, our own 3D engine, and your Chromium extensions still run.</b>
</p>

<p align="center">
  <b>Coming soon</b> · <a href="https://sanderlingbrowser.com">sanderlingbrowser.com</a> · <a href="https://x.com/getsanderling">X</a> · <a href="https://bsky.app/profile/sanderlingbrowser.com">Bluesky</a> · <a href="https://www.youtube.com/@SanderlingBrowser">YouTube</a>
</p>

Most new browsers are Chromium with a different coat of paint. Sanderling is not. It is written mostly in Rust, on the [Servo](https://servo.org/) engine, and where the parts that make a browser quick were missing or written in C++, we are building our own.

![Sanderling showing this repository, with its tabs in a list at the side](pictures/browser.png)

<p align="center"><sub>This page, opened in Sanderling. The scripts on it run in our own JavaScript engine.</sub></p>

## Our engines

**JavaScript, in Rust.** Our engine grew from the open source [j8](https://github.com/0x00-Community/j8). It reads large scripts on several processor cores at once, turns the functions a page uses most into machine code, for WebAssembly too, and moves objects together in memory so that a page left open can give memory back. It already runs GitHub, big news sites and whole ad blockers in our test builds.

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

And we measure it. We film Sanderling, Brave and Chrome loading the same real sites on the same PC. Right now Brave or Chrome still crosses the line first on most of them, and closing that gap is what we work on every day. We plan to show those films when Sanderling comes out, with the sites where we lose left in.

## Your Chromium extensions

Sanderling runs extensions made for Chrome, unmodified. That takes background workers, popups, content scripts kept apart from the page, and the request blocking that Chrome has taken away: **the original uBlock Origin works here.**

![The Dark Reader extension darkening a page in Sanderling, with its popup open](pictures/extensions.png)

<p align="center"><sub>Dark Reader and the original uBlock Origin running side by side in Sanderling.</sub></p>

| Extension | In our tests |
|---|---|
| uBlock Origin, uBlock Origin Lite | Block requests, hide ads, popup and settings open |
| Dark Reader | Darkens pages, popup and settings work |
| Bitwarden | Logs in, opens the vault, fills in login forms |
| Privacy Badger, AdGuard | Block trackers and ads, popups open |
| Vimium, Stylus, Violentmonkey | Keyboard control, your own styles, your own scripts |

No extension is included. You add the ones you want, and many we have not tried yet will not work.

## Features

✅ works in our test builds · 🧪 being tested · 🔨 not there yet

| | Feature | |
|:-:|---|---|
| | **What sets it apart** | |
| 🧪 | Our own JavaScript engine | Runs real sites. Still slower than Firefox's engine on some heavy pages |
| 🧪 | Our own WebGL | Runs full 3D scenes |
| ✅ | Chromium extensions, unmodified | With popups, background workers and request blocking |
| 🧪 | A sandbox for web pages | Pages get processes of their own, locked down on Windows first |
| | **Privacy** | |
| ✅ | Ad and tracker blocking | On from the start, with EasyList and EasyPrivacy. One click allows a site |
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
| 🧪 | macOS | On Apple silicon |
| 🧪 | Linux | Packages for Ubuntu, Debian and Fedora |
| 🧪 | Installer and automatic updates | Every update is signed |

## Can I try it?

Not yet, but soon. There is no download or code here so far. The first release will be an early preview: exciting to play with, not ready for your banking or passwords, and some sites will look wrong.

**To be there when it lands**, choose Watch at the top of this page, or follow [X](https://x.com/getsanderling), [Bluesky](https://bsky.app/profile/sanderlingbrowser.com) or [YouTube](https://www.youtube.com/@SanderlingBrowser).

## Why "Sanderling"?

A sanderling is the little shorebird that sprints along the edge of the waves, always a step ahead of the water. Small, quick, always running.

<p align="center"><sub>Sanderling is not part of the Servo project, and neither Servo, Brave nor Google endorses it. The extensions named here belong to their makers.</sub></p>
