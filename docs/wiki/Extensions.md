# Extensions

Being able to run Chromium's extensions was among the first requirements. It is also the largest interface in the project, with hundreds of functions that Chromium documents only by example. This is how it works, how far it is, and what we would do again.

## State

On 31 December 2026 we tried the 200 most used extensions of the Chrome Web Store on Linux. 31 did their job, 7 did it in part, and 2 didn't work. 38 need a program of their own on the computer. The other 122 start but couldn't be judged, mostly because they need an account or a server that our tests can't reach. Three days before, 30 worked, 17 did in part and 51 didn't, by a milder rule. Now only what we have seen doing its job counts as working. So the number that says most is the one of failures. [Below](#why-extensions-fail) are the reasons for the 51, which are more useful than any count.

Extensions come from the Chrome Web Store, a folder, a `.zip` or a `.crx`.

## Content scripts and their own world

An extension's script in a page sees the same document as the page but not the page's variables, and the page mustn't see the script's. This is an *isolated world*. Servo had none, so [we added them to the engine](Hosting-the-Engine-in-Servo.md#isolated-worlds): a second global object, and for each DOM object that such a script touches, a second JavaScript object for the same element.

**Compile once.** uBlock Origin Lite brings 1 MB of scripts for every page. Compiling them took 50 ms, running them 3. They are now compiled once per process, ahead of the first page and on other threads, which leaves about 12 ms per page. This was the largest cost of having an extension at all.

## Blocking requests, twice

Chromium has two ways, and both have to work.

**Rules** (`declarativeNetRequest`). The extension hands over a list, and the browser applies it. [rules.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/extensions/rules.rs) compiles it to sorted arrays, stores these on disk, and network threads search them. It is the same idea as in [the ad blocker](Ad-Blocking.md#checking-a-request).

**Listeners** (`webRequest`). The extension's script is asked about each request and may refuse it. Chrome has given this up for normal extensions, partly since it is slow. The original uBlock Origin needs it, and runs here unmodified. How slow it is depends on who waits. Each listener comes with a filter, which network threads check natively, so most requests never reach the script. The rest go to the extension in batches. Only the request itself waits for the answer, for 30 s at most, and no thread does. With 300 images on a page, the first page after a start took 280 ms with uBlock Origin, against 205 without.

## The background page

An extension's central script is a service worker in today's format. Real ones are [there for pages](Networking-Cookies-and-Storage.md#service-workers) since preview.28, and extensions came earlier. Their script runs in a hidden page that looks to it like a worker. That was much quicker to build. As in Chrome, it closes after 30 seconds with nothing to do and opens again for the next event, so extensions can't keep things in variables. While it is open, it costs some megabytes, about 15 for uBlock Origin Lite.

## Why extensions fail

Of the 51 failures in December:

| Reason | How many |
|---|---|
| Settings for a proxy | 12 |
| One small function that was missing | 11 |
| Recording the screen or sound | 7 |
| A side panel | 6 |
| Signing in through `chrome.identity` | 5 |
| `window` or `localStorage` couldn't be replaced by the script | 5 |
| Not found out | 3 |

The second row was the lesson. An extension calls `chrome.something.onChanged.addListener()` at its start, for a feature that most users never touch. If `something` is undefined, the script ends there and nothing works. So, for every interface that we don't support, there should at least be an object that takes listeners and never calls them, and functions that refuse politely.

Signing in, side panels, proxies, `chrome.history` and recording are done by now.

A later case shows a mistake of another kind. Some sites shut their own pages off from others with headers. We applied these to what an extension *fetches* from such a site as well, as if its own page had turned into that site's page. Its pop-up then said "Load cancelled". Since preview.30, the headers only count for [what becomes a page](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/fetch/methods.rs). What an extension may load is still decided by its permissions.

## Files, and where they come from

A `.crx` is signed. We check the signature, so the id of an extension is the true one, and also limit the size of what is unpacked. A signature from the store says that it came from there, not that it is harmless. Before installing, a window says in words what the extension may do.

**From the store.** The button on the store's pages works only in Chrome. So on the page of an extension the browser shows [a notice of its own](https://github.com/sanderlingbrowser/sanderling/blob/main/src/browser/extension_store.rs), which no page can press.

**Updates** ([updating.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/extensions/updating.rs)). An extension with a hole that never gets a new version is a danger, so they look for updates every five hours, as in Chrome. Three rules:

- A new version must be signed for the same id. One from the store needs the store's own signature too, so a stolen key of the maker isn't enough.
- If it wants to do more than the old one, it waits for you to say yes.
- The store's answers also say which extensions turned out to be malware. Those are switched off.

This has a price in privacy. The store's server, or that of the maker, learns which extensions you have. There is no way to ask for updates without that, so there is a switch.

**No code from elsewhere.** Pages of extensions in the newer format (manifest version 3) run only scripts from the extension's own files, and no code from strings, whatever the extension asks for. Unlike Chrome, we still install one that asks for more. It just doesn't get it.

**Companion programs** (native messaging) let an extension talk to a program on your computer, as password managers do. That program runs outside of any sandbox. So the user is asked the first time, by the browser, for this pair of extension and program.

## Recording a tab or the screen

An extension that records sees what you see, in every tab. So the permission to install it isn't enough. For a tab, you must have clicked something of the extension's in that tab. For a screen or a window, you choose each time in [a window of the browser's](https://github.com/sanderlingbrowser/sanderling/blob/main/src/capture_dialog.rs).

What the extension then gets is a name that is hard to guess. It is good for one page of that extension, once, for a few seconds. The engine looks it up in [the browser's process](https://github.com/sanderlingbrowser/sanderling/blob/main/media/src/capture.rs), which knows by itself which page is in which process and tab. Recordings are WebM files.

## Extensions that control pages

AI assistants for the browser see a page, click and type. They do it through `chrome.debugger`, which gives an extension Chrome's whole DevTools protocol, and is the strongest thing an extension can have. We have it since preview.29, answered by [the same code](https://github.com/sanderlingbrowser/sanderling/blob/main/src/page_control.rs) as [Playwright](AI-Agents.md#and-then-we-built-both-after-all).

There is one big difference between the two. Playwright gets an empty profile. Here, you are signed in. So an extension gets the page and not the browser: no files, no cookies of other sites, nothing in the browser's own pages, the store, or other extensions. If a password manager shows its box in the page, the controlling extension can do nothing there. And as long as it goes on, a bar says which extension it is, next to a button that stops it.

It can also put tabs into groups, which such assistants use to show which tabs are theirs. Only extensions can make groups so far.

Claude in Chrome opens its window with this. We haven't seen it do a whole task yet.

## Moving in from another browser

You can bring extensions with their data from Chrome or Brave. This was unexpectedly deep. Settings are in LevelDB, a database format of Google's. IndexedDB's data is LevelDB as well, with keys in an encoding of its own, and values in V8's format for structured data, wrapped in Blink's. We read both databases with readers written in Rust ([store/](https://github.com/sanderlingbrowser/sanderling/tree/main/store)). For the values, we don't trust our knowledge of every type, so a small script in a hidden page of that extension puts them together, with the real constructors.

It copies and never changes the other browser's files. If it's interrupted, it goes on where it stopped.

## User styles

Stylesheets from an extension are "user stylesheets" in CSS terms. They have their place in the cascade, reach into shadow trees, and don't show up in `document.styleSheets`. Servo had no such thing per page. Dark Reader, which was the first extension to work, and every ad blocker need it.

## What is left

In the order in which we would do it:

1. **Request bodies** in `webRequest`, and changing request headers by rules.
2. **Windows.** `chrome.windows.create` opens a tab.
3. **In content scripts:** `onclick` set by a script should belong to its world, and custom elements don't work there.
4. **Real service workers** for the background script, now that pages have them.
5. **Accounts for tests**, so that the 122 can be judged, and the same round on Windows and macOS.
