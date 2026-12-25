# Using Sanderling

A web browser written mostly in Rust, built on the [Servo](https://servo.org/) engine.

This is an early preview, and not safe enough for banking, passwords or anything private. On Windows, pages run in a sandbox, in processes of their own (`sandbox` and `engine/servo-constellation/gateway.rs`), but drawing and decoding video still happen outside of it. On Linux and macOS there is no sandbox yet. It has tabs, an address bar that also searches (with Brave Search), typing into pages, drop-down lists, page messages, a right-click menu, page zoom, full screen, bookmarks, uploads, a search on the page, windows for HTTP sign-in, printing, and downloads, which are lost when the browser closes before they are done. It blocks ads and trackers, see below. Cookies and what sites store are kept in the folder `profile` of Sanderling's data folder. Only the cookies are encrypted there, on Windows, and on a Mac if the app is signed with a certificate from Apple (`src/import/sign_ins.rs` says why). They are saved within seconds, and when the browser is closed. Which site gets which cookies follows the rules of Chrome (`engine/servo-net-traits/cookie_context.rs`). Sign-ins that a site made for one session end when you start the browser again, unless it opens your last tabs. Passkeys and security keys work on Windows, which asks for them in its own window: with Windows Hello, a key that is plugged in, or a phone (`passkeys`). On Linux and macOS, sites offer another way to sign in. Extensions work in part, see below.

When an error in the engine ends a page, its tab says so, and reloading brings the page back. The place in the code and the version are noted in the file `crashes.txt` in Sanderling's data folder (`%LOCALAPPDATA%\Sanderling` on Windows, `~/Library/Application Support/Sanderling` on a Mac), without addresses or content of pages. It is sent nowhere.

The address bar searches the pages you have been to and your bookmarks while you type: by any words in the title, the address, or the description that a page gives of itself. Those you use most and lately come first, and so does what you chose before after typing the same. The arrow keys choose one, also in an empty address bar, and Shift+Delete takes it out of the history. Addresses of sites that you have typed before, or been to more than once lately, are completed.

History stays on this computer, in the file `history.sqlite3` in the data folder. It is not encrypted. A page counts after a second, or once it has loaded. Right-click the address bar or press Ctrl+Shift+Delete to clear the last hour, the last day or everything, or to stop keeping history. At most 100,000 pages are kept. `src/history/index.rs` describes how the search works; `cargo test --release --bin sanderling speed -- --ignored --nocapture` measures it.

Bookmarks: the star in the address bar or Ctrl+D keeps a page, a right click on the bookmarks bar has the rest, and Ctrl+Shift+B hides the bar. Bookmarks and folders on the bar can be dragged. They are in the file `bookmarks.json` in the data folder; `src/bookmarks.rs` describes it. Extensions with the permission can use them too (`chrome.bookmarks`).

Windows: all of them share one engine, and with it cookies, history, bookmarks and settings (`src/browser/windows.rs`). After a restart or a crash they come back as separate windows.

Private windows are purple, and run in a process of their own that gets no folder to write to (`src/private.rs`). Cookies, site data and downloaded pages are only in its memory, and end with the last private window. They show the bookmarks and suggest pages from the history, but add nothing to it. What you choose to keep stays: downloaded files and new bookmarks. Extensions are off there. `sanderling --private` starts with one.

If Sanderling is started while it runs, the new link opens in the running window (`src/running.rs`). That is for each data folder, so a copy with another `LOCALAPPDATA`, or `XDG_DATA_HOME` outside of Windows, runs beside it. So does one that is started with `--left-monitor`, `--allow-ads`, `--extension` or `--measure`.

| Keys | |
|---|---|
| Ctrl+T, Ctrl+W, Ctrl+Shift+T | open a tab, close it, open the last closed tab or window again, or the tabs of the last time |
| Ctrl+N, Ctrl+Shift+N | open a window, open a private window |
| Shift+click | open a link in a new window |
| Ctrl+Tab | go to the last used tab, and on to those before it while Ctrl stays down |
| Ctrl+Page Down, Ctrl+Page Up, Ctrl+1 to Ctrl+9 | go to another tab, in the order of the strip |
| Ctrl+Shift+Page Up, Ctrl+Shift+Page Down | move the tab |
| Ctrl+Shift+comma | show the tabs at the side, or at the top again |
| Ctrl+F, F3, Shift+F3 | find on the page, the next place, the one before |
| Page Down, Page Up while finding | the next place that is not on the screen yet, the one before |
| Ctrl+O | open a file |
| Ctrl+P | print the page, or save it as a PDF |
| Ctrl+L, Alt+D or F6 | go to the address bar |
| Alt+Enter | open the typed address in a new tab |
| Ctrl+Shift+Delete | clear the history |
| Alt+Left, Alt+Right, F5, Alt+Home | back, forward, reload, start page |
| Ctrl+plus, Ctrl+minus, Ctrl+0 | zoom |
| F11 | full screen |
| Ctrl+Shift+W | close the window |

Ctrl or the middle button opens a link in a new tab, also in a frame. Tabs can be dragged, and a right click on one has the rest, also for Ctrl+Tab to go through the tabs in order (`tabs_in_order` in `settings.json`). Copied links keep the letters of all languages, except in the name of the site, where letters that look alike could mislead.

"Show tabs at the side" in the menu of a tab puts the tabs into a list at the left. Its right edge can be dragged, and the button at its top leaves only the icons; the names then show while the mouse is there. `vertical_tabs`, `narrow_tabs` and `tabs_width` in `settings.json` keep that. The list is in `src/side.rs`.

Printing shows the sheets first, as they will come out. It uses the styles that a page has for `print`, and leaves backgrounds out unless "Backgrounds" is ticked. `src/printing.rs` describes how it works. The printer, the paper and that choice are remembered (`printer`, `paper` and `print_backgrounds` in `settings.json`). Linux needs CUPS (`lp`) for printers, but not for PDFs. `sanderling --pdf page.pdf https://example.com` saves a page as a PDF without opening a window.

After a crash Sanderling offers to open the tabs again. "Always start with the tabs of last time" in the menu of a tab does that at every start (`reopen_tabs` in `settings.json`). The open tabs are kept in the folder `sessions` in the data folder, with their addresses and titles. `src/session.rs` describes it.

On a Mac, Cmd takes the place of Ctrl, except in Ctrl+Tab. Cmd+[ and Cmd+] go back and forward, Cmd+Shift+[ and Cmd+Shift+] go to another tab, Ctrl+Cmd+F fills the screen, and a click with Ctrl is a right click.

A tab that has not been looked at for 10 minutes sleeps: its page is taken out of memory and loaded again when the tab is chosen, scrolled to the same place. Tabs stay awake when something has been typed into them, when they play sound or video, when they have changed their title in the background, as chats do, or when another tab belongs to them. `sleep_after_minutes` in `settings.json` changes the time, and 0 turns it off.

Sanderling is as large as the system asks for, as Chrome is: the scale of the screen times the text size, which on Windows is in the settings under Accessibility and in GNOME under Large Text. macOS keeps its text size for Apple's own programs. `src/text_size.rs` reads it.

Sites on the internet cannot reach this computer or devices in the network around it, such as a router or a printer. A site that needs to, such as one that plays from your own media server, can be named in `local_network_allowed_on` in `settings.json`, as in `["example.com"]`. The code is in `src/local_network.rs`.

If 3D pages make trouble with your graphics driver, `"webgl": false` in `settings.json` turns WebGL off from the next start.

If pages do not open at all on Windows, `"sandbox": false` in the same file turns off the sandbox. That is less safe: a page that finds a bug in the browser can then reach your files.

## Updates

On Windows, the copy from the setup program keeps itself up to date. It looks for a new version a minute after the start and every four hours, with a request that is the same for everybody. Every update has to be signed. A button next to the address bar offers a restart with the same tabs, and a right click on the address bar lets you turn updates off. The copy from the zip, and those for macOS and Linux, do not update themselves. [updater/README.md](../updater/README.md) has the details.

## Ad blocking

Ads and trackers are blocked from the start, without an extension, with [EasyList and EasyPrivacy](../lists/README.txt). The shield next to the address bar says how many requests of the page were blocked. A click on it allows ads on the site or turns blocking off. In `settings.json` that is `ads_allowed_on` and `ad_blocking`. `--allow-ads` turns it off for one run, to compare.

The lists come with the program in the folder `lists`. Newer versions are fetched from easylist.to every four days, as the lists ask for, while ad blocking is on. Extensions see requests first, so uBlock Origin or another ad blocker can run at the same time.

A request is checked in 2 to 3 microseconds, on the network's threads. Elements are hidden by a stylesheet with only the rules that the page's classes, ids and links can match. The code is in `src/ad_block`. `cargo test --release --lib real_lists -- --nocapture` measures it.

Some sites test for ad blockers and cover the page until ads are allowed. The lists have rules for many of them, such as `example.com##+js(set, name, value)`, which change what a page's scripts can do. `src/ad_block/page_script.js` does the kinds that EasyList and EasyPrivacy use, only on the sites named. Sanderling's own rules, one for Yahoo's test, are in `src/ad_block/own.txt`.

Ads in YouTube's videos come from the site itself, so no address can be blocked. `src/ad_block/youtube.js` jumps over them, unseen and without sound, as soon as they begin. Videos without an ad start as fast as before. YouTube still holds back a video that came with one, often for 5 to 15 seconds. YouTube changes its ads often, so this can stop working until an update. Ads that a site joins into the video itself are not blocked.

Rules that need more than that are left out: most selectors that only ad blockers have, such as `:has-text()` (but not `:style()`), and rules for content security policies. Sites that no rule is for can still notice the ad blocker and ask to allow ads.

## Pop-ups

A page can open a window or a tab only right after a click or a key press in it, and one for each. A link that was clicked opens in any case. The rest is blocked, from the start. A notice says so, unless the lists of the ad blocker name the window as advertising: it can open the window after all, or allow pop-ups on the site from now on. The menu of the shield has the same, and turns the blocking off. In `settings.json` that is `pop_ups_allowed_on` and `pop_up_blocking`.

While ad blocking is on, a window that EasyList names is blocked even after a click, and a new tab that goes to such an address before the user has done anything in it closes again.

The browser counts the clicks that it has sent to a page, and does not rely on what the page's process says (`src/pop_ups.rs`, `src/tabs.rs`). `cargo test --release --test pop_ups` tries it with real clicks.

## For AI agents

An agent on the same computer can use Sanderling right away: it has an [MCP](https://modelcontextprotocol.io/) server inside, so there is no driver, extension or other program to install. `sanderling --mcp-setup` prints what to enter for your agent, for example:

```
claude mcp add sanderling -- "C:\path\to\sanderling.exe" --mcp
```

The agent then has eleven tools: `open`, `read`, `click`, `fill`, `press`, `scroll`, `go`, `tabs`, `wait`, `screenshot` and `evaluate`. Pages come as text, with a number for each link, button and field, and at most 10,000 characters at a time. After a click the agent gets only what is new on the page. There is no window, unless you add `--show`: then you can watch, help by signing in, and stop the agent by closing the window.

`sanderling --read URL` prints the text of one page, for scripts.

What keeps this from being a way in:

- The agent starts the browser itself and talks to it over standard input and output. No port is opened, so neither web pages nor other computers can reach it. A Sanderling that you have opened yourself cannot be driven.
- Each agent has a new, empty profile, deleted at the end. It never sees your tabs, cookies, history, extensions or clipboard.
- Pages that come from the internet cannot reach this computer or the local network, also not through a redirect or a name that leads there. The agent itself can open such addresses, to test your own sites. Nobody can open files or the addresses at which cloud machines keep their keys.
- What a page says stands between marks that the page cannot know, and the agent is told not to take orders from it. Text that people cannot see is left out. A page can still try to talk an agent into something, so give agents only accounts and tasks that they may get wrong.
- Pages can tell that a program is at work: `navigator.webdriver` is true.

Pages run in the sandbox on Windows, and without one on Linux and macOS, as in the browser. Uploads, downloads and permissions such as the camera are not possible. Behind a proxy, the proxy decides which addresses names lead to. On Linux it needs `libEGL.so.1`, but neither a display nor a graphics card. The code is in `src/agent`, and `cargo test --release --test agent` tries it.

## Extensions

```
sanderling --extension FOLDER URL
```

This loads an unpacked Chromium extension. Repeat it for more than one. Without a command line, put its folder in a folder named `extensions` next to the program, or on a Mac in `~/Library/Application Support/Sanderling/extensions`. Try it with `extensions/page-tweaks`.

Alt+1 opens the popup of the first extension, Alt+2 that of the second, and so on. On a Mac it is Ctrl+1 and Ctrl+2. The shortcuts that extensions suggest work too, such as Alt+Shift+T for `page-tweaks`. Escape or a click next to a popup closes it.

These parts work:

- Content scripts and stylesheets. The scripts run apart from the page's own, as they do in Chrome.
- Background scripts and service workers. They run in a hidden page, which closes after 30 seconds with nothing to do and opens again for the next event.
- Popups and options pages.
- `chrome.runtime`, `storage`, `i18n`, `tabs`, `windows`, `alarms`, `commands`, `permissions` and `action`, for the most part. `src/extensions/calls.rs` has the list.
- `chrome.webRequest`: all events but `onAuthRequired`, without the bodies of requests. With the permission `webRequestBlocking`, an extension can also stop, redirect and change requests. Unlike Chrome, this works for every extension that asks for it.
- `chrome.declarativeNetRequest`: blocks, redirects and changes requests by an extension's rules. Changes to the headers of requests do not work yet.
- `chrome.scripting`, and the functions of `chrome.tabs` that it took the place of: scripts and styles for open pages, and content scripts that are added while the browser runs.
- `chrome.contextMenus`: entries in the right-click menu of a page. Those for an extension's button show when you click it with the right mouse button.
- `chrome.notifications`: cards in the lower right corner of the window, with up to two buttons.
- `chrome.bookmarks`, and `chrome.cookies` for the sites that the extension may use.
- `chrome.permissions`: an extension can ask you for more than it has at first. The question is a card in the corner of the window. With `activeTab` it may use the page that is open when you click its button, and no other.
- `chrome.userScripts`. Unlike Chrome, this works for every extension that asks for it.
- A page of its own for new tabs, icons that a script draws for its button, and `chrome.tabs.captureVisibleTab`.
- `chrome.webNavigation` and `chrome.offscreen`.
- `chrome.downloads`, without pausing, without a choice of the folder, and without `onDeterminingFilename`. `open` shows the file in its folder, where it is up to you to open it.
- `chrome.idle`. On Windows it knows about the whole system, and whether the screen is locked. Elsewhere it only knows about Sanderling's own window.
- Databases (`indexedDB`), and `navigator.locks` between an extension's own pages.

The original uBlock Origin, which Chrome no longer runs, works without changes, as far as it was tried on Linux: it blocks requests, hides ads, and its popup, settings, filter lists, element picker and "Block element…" in the right-click menu open.

Dark Reader, uBlock Origin Lite and Bitwarden work without changes, as far as they were tried on Linux and Windows. In Bitwarden that is: log in, see the vault, copy from it, and fill in a login form from the popup or from the menu in the form's fields.

The side panel, `chrome.history`, `chrome.identity` and messages to other programs do not work yet. Their functions are there, so that extensions start, but fail or do nothing. Sanderling names the parts of an extension that it does not support when it loads it.

An extension's data is kept in the folder `extensions` of the data folder.

The engine changes behind this are in `engine/`, with their limits in `engine/README.md`.

## Importing from Brave or Chrome

On its first start Sanderling offers to import from the default browser, if that is Brave or Chrome, or else from the one that is there. Later, right-click the bookmarks bar for it.

- Bookmarks come with their folders and icons. What is there already is not added twice.
- Settings: the search engine, the pages to start with, the folder for downloads and the page zoom.
- History, with the icons of the sites. The descriptions of pages are not in it, and come as you visit them again.
- Sign-ins: Brave and Chrome encrypt their cookies so that no other program can read them, and Sanderling does not try to. Instead it writes a small extension (`src/import/helper`) that you add to the other browser yourself. It sends the cookies to Sanderling on the same computer, and removes itself. Google and YouTube are left out, because they tie sign-ins to the browser they were made in. Other sites can ask for a new sign-in too.

On Windows, cookies on disk are encrypted with your Windows account, on a Mac with a key in your keychain if the app is signed with a certificate from Apple. That does not protect them from other programs that you run, or from a page that breaks out of the engine on Linux and macOS, where there is no sandbox yet.

Passwords, open tabs and extensions are not imported.
