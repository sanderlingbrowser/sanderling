# Architecture

A map of the whole. Each part has a page of its own, and this one says how they fit.

## From an address to a picture

```mermaid
flowchart TB
  subgraph shell["src/: the browser's own parts"]
    window["Window, tabs, address bar"]
    ext["Extensions"]
    ads["Ad blocker"]
  end
  subgraph main["Engine, in the browser's process"]
    con["Constellation"]
    net["servo-net<br>requests, cookies, cache"]
    storage["servo-storage<br>localStorage, IndexedDB"]
    paint["servo-paint, WebRender"]
  end
  subgraph help["Helpers, locked in"]
    read["servo-net<br>TLS, HTTP, unpacking"]
    gl["servo-webgl, wgpu"]
    media["media/<br>decoders"]
  end
  subgraph page["A page's process, locked in"]
    script["servo-script: DOM, events"]
    js["js/: our JavaScript engine"]
    layout["servo-layout, Stylo"]
  end
  window --> con
  con <--> script
  script <--> js
  script <--> layout
  script -- requests --> net
  script --> storage
  net <-- sockets --> read
  net --- ads
  net --- ext
  layout -- display list --> paint
  script -- WebGL commands --> gl
  gl -- shared pictures --> paint
  script -- samples --> media
  media -- pictures --> paint
  paint --> window
```

1. The **shell** hands an address to the engine, by way of a `WebView`.
2. The **constellation** decides which process the page belongs to. It knows all tabs, frames and histories, and is the only one that does.
3. **Network** threads ask the ad blocker and the extensions, look into the cache, and connect. [A helper](Processes-and-Sandbox.md#helpers-that-know-one-thing) reads what comes back, and the first bytes go to the page's process.
4. The page's **script thread** builds the DOM from HTML, and runs scripts in our JavaScript engine.
5. **Layout** computes styles with Stylo and then boxes, on several threads, and describes the result in a display list.
6. The **painter** draws that list with WebRender, on the graphics card, straight into the window.

Then everything repeats, for each change, at best within a few milliseconds.

## Who is where

| Folder | Lines of Rust, roughly | What it is |
|---|---|---|
| `engine/` | 974,000 | Changed crates of Servo, Stylo, WebRender and others |
| `js/` | 271,000 | The JavaScript engine, grown from j8, and its connection to Servo |
| `src/` | 101,000 | The browser |
| `webgl/` | 35,000 | WebGL on wgpu, with checker and translator |
| `media/` | 24,000 | Player, files, decoders, sound, recording |
| `calls/` | 13,000 | Video and voice calls (WebRTC) |
| `capture/` | 9,200 | Cameras, microphones, screens |
| `sandbox/` | 3,900 | The walls around a page's process |
| `store/` | 2,700 | Databases: redb, and readers for SQLite and LevelDB |
| `memory/` | 2,600 | The allocator |
| `crypto/` | 1,400 | Connects rustls with Graviola and RustCrypto |
| `installed-fonts/` | 3,800 | Finds the system's fonts |
| `vault/` | 1,900 | Encrypts what is kept on disk |
| `updater/` | 3,300 | Installer, updates, signatures |
| `passkeys/` | 1,000 | Windows' passkeys |
| `authenticator/` | 5,000 | Passkeys on Linux and macOS |
| `pdf/` | 2,400 | Reads PDF files for the viewer, and fills in forms |
| `voice/` | 2,000 | Listen Mode |
| `film/` | 3,800 | Traces the light for the scene of the new tab |
| `focus/` | 1,000 | Judges pages for Focus Mode |
| `imagine/`, `policy/` | 3,300 | Avatars from words, and what they don't show |
| `notifications/` | 1,200 | Notifications through each system |
| `push/`, `push-relay/` | 1,000 | Messages from sites, and the server for them |
| `location/` | 600 | Asks the system where the computer is |

Counted with `wc -l`, tests and generated code included, at preview.28, and the last ones, from `authenticator/` on, at preview.33. Most of `engine/` was written by the Servo project and Mozilla.

Not in the table: some hundreds of crates from crates.io, among them the parts of Servo that we don't change.

## Threads

In the browser's process:

- **The main thread** owns the window, tabs and extensions, and calls the painter. It must never wait for a page. Most cases of "the whole browser hangs" were a wait in there.
- **The constellation thread** handles messages and does nothing slow.
- **Network threads**, as many as tokio likes.
- **WebRender's threads**: one makes frames from scenes, one builds scenes, and some draw glyphs.
- **One thread for each database.**

In the helpers: the WebGL thread, one for all pages, plus one that waits for the card, and a thread for each decoder.

In a page's process:

- **The script thread**, one for all pages of the process. JavaScript, DOM, and the start of each layout happen there. It is the bottleneck of almost everything.
- **A shared pool** of at most eight for styles, layout, garbage collection and compiling. [Why shared](Memory-Across-the-Browser.md#threads).
- **Workers**, each with its own JavaScript runtime.

## Messages

Servo's threads talk by channels, and these work the same between processes: small things are serialized, large ones lie in shared memory. That is why the sandbox could be added without a redesign. It is also a trap, since a call that takes a microsecond within a process takes a hundred between two, and looks the same in the code. [What it costs](Processes-and-Sandbox.md#what-it-costs).

All messages from a page pass [the gateway](Processes-and-Sandbox.md#the-guard-at-the-door).

## One frame

What happens when a script moves a box, with the time that each part may take at 60 Hz (16.7 ms in all):

1. The painter announces the next frame to the page.
2. `requestAnimationFrame` functions run. They change styles.
3. Stylo computes styles for what has changed.
4. Layout updates boxes. If only `transform` or `opacity` changed, [layout and display list are skipped](Painting-and-Frame-Pacing.md#what-must-not-depend-on-the-page).
5. The display list goes to WebRender, which finds out what is visible and what can be kept from the last frame.
6. The card draws, and the window shows it.

Steps 2 to 4 are on the script thread, and 5 and 6 aren't. So scrolling stays smooth when a script is slow.

## Principles

They aren't written down in the code, and explain much of it:

- **Ask nobody on the way.** Decisions about a request, a frame or a draw are made by the thread that has it, from data that was put there before. Filter rules, cookies and picture keys are examples. Asking another thread costs more than any computation.
- **The browser decides, the page asks.** Whatever a page claims can lead to a refusal at most.
- **Everything that is kept has a limit** in bytes, and mostly in time.
- **Follow Chrome** where the web's rules leave a choice, or where they and the web disagree.
- **No second way.** Once SpiderMonkey, SQLite or GStreamer was replaced, the old one was removed. Two implementations mean two sets of faults.
- **Say no aloud.** If something fails, such as the sandbox, a missing driver, or an extension's function, somebody gets told.

## Where to start reading

- One request: `http_loader.rs` in [servo-net](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/http_loader.rs)
- One page's life: `script_thread.rs` in [servo-script](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/event_loop/script_thread.rs)
- One frame: `painter.rs` in [servo-paint](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint/painter.rs)
- What a page may do: [gateway.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/gateway.rs)
- One tab: [tabs.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/tabs.rs)
- One function in JavaScript: [Compiler](JavaScript-Compiler.md)
