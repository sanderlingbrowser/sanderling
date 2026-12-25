<p align="center">
  <a href="https://sanderlingbrowser.com"><img src="pictures/banner.png" alt="A sanderling, a small shorebird, running along the edge of the waves"></a>
</p>

<h1 align="center">Sanderling</h1>

<p align="center">A quick little browser, built in Rust.</p>

<p align="center"><b>Coming soon to Windows</b> · <a href="https://sanderlingbrowser.com">sanderlingbrowser.com</a></p>

Sanderling is a new web browser that is not built on Chromium. It is written mostly in Rust, on the [Servo](https://servo.org/) engine, and puts memory use and page loads first.

![Typing "rust" in the address bar finds pages from the history by title and address](pictures/address-bar.png)

## What it does today

- **Blocks ads and trackers** from the start, with the public lists EasyList and EasyPrivacy.
- **Finds pages as you type**, through your history and bookmarks. Your history stays on your computer.
- **Runs some Chromium extensions** unmodified, such as Dark Reader and uBlock Origin Lite. None are included, you add them yourself, and many others do not work yet.
- **Plays video**, YouTube included.
- **Puts unused tabs to sleep** and gives their memory back.

## In the works

- Our own JavaScript engine in Rust, grown from the open source [j8](https://github.com/0x00-Community/j8)
- Our own WebGL in Rust, for 3D pages
- Versions for macOS and Linux

## Can I try it?

Not yet. There is nothing to download so far. The first release will be an early preview, not something for banking or passwords, and it will be announced here and on [sanderlingbrowser.com](https://sanderlingbrowser.com). To hear about it, choose Watch at the top of this page, or follow Sanderling on [X](https://x.com/getsanderling), [Bluesky](https://bsky.app/profile/sanderlingbrowser.com) or [YouTube](https://www.youtube.com/@SanderlingBrowser).

A sanderling is the little shorebird that sprints along the edge of the waves. Small, quick, always running.

Sanderling is not part of the Servo project, and neither Servo, Brave nor Google endorses it.
