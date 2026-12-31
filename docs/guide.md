# Using Sanderling

A web browser written in Rust, built on the [Servo](https://servo.org/) engine.

This is an early preview, and not safe enough for banking, passwords or anything private. Pages run in a sandbox, in processes of their own (`sandbox` and `engine/servo-constellation/gateway.rs`), but drawing and decoding video still happen outside of it. It has tabs, an address bar that also searches (with Brave Search), typing into pages, drop-down lists, page messages, a right-click menu, page zoom, full screen, bookmarks, uploads, a search on the page, windows for HTTP sign-in, printing, and downloads, which are lost when the browser closes before they are done. It blocks ads and trackers, see below. Cookies and what sites store are kept in the folder `profile` of Sanderling's data folder. Only the cookies are encrypted there, on Windows, and on a Mac if the app is signed with a certificate from Apple (`src/import/sign_ins.rs` says why). They are saved within seconds, and when the browser is closed. Which site gets which cookies follows the rules of Chrome (`engine/servo-net-traits/cookie_context.rs`). Sign-ins that a site made for one session end when you start the browser again, unless it opens your last tabs. Passkeys and security keys work on Windows, which asks for them in its own window: with Windows Hello, a key that is plugged in, or a phone (`passkeys`). On Linux and macOS, sites offer another way to sign in. Extensions work in part, see below.

When an error in the engine ends a page, its tab says so, and reloading brings the page back. The time, the version and the place in the code are noted in the file `crashes.txt` in Sanderling's data folder (`%LOCALAPPDATA%\Sanderling` on Windows, `~/Library/Application Support/Sanderling` on a Mac), without addresses or content of pages. It is sent nowhere.

The address bar searches the pages you have been to and your bookmarks while you type: by any words in the title, the address, or the description that a page gives of itself. Those you use most and lately come first, and so does what you chose before after typing the same. The arrow keys choose one, also in an empty address bar, and Shift+Delete takes it out of the history. Addresses of sites that you have typed before, or been to more than once lately, are completed.

History stays on this computer, in the file `history.redb` in the data folder. It is not encrypted. A page counts after a second, or once it has loaded. Right-click the address bar or press Ctrl+Shift+Delete to clear the last hour, the last day or everything, or to stop keeping history. At most 100,000 pages are kept. `src/history/index.rs` describes how the search works; `cargo test --release --bin sanderling speed -- --ignored --nocapture` measures it.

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
| Ctrl+S | save the page as one file |
| Ctrl+L, Alt+D or F6 | go to the address bar |
| Alt+Enter | open the typed address in a new tab |
| Ctrl+Shift+Delete | clear the history, or cookies and other site data |
| Ctrl+, | open the settings |
| Alt+Left, Alt+Right, F5, Alt+Home | back, forward, reload, start page |
| Escape, while a page loads | stop loading |
| Ctrl+plus, Ctrl+minus, Ctrl+0 | zoom |
| F11 | full screen |
| Ctrl+Shift+W | close the window |

Ctrl or the middle button opens a link in a new tab, also in a frame. Tabs can be dragged, also to other windows, and a right click on one has the rest, also for Ctrl+Tab to go through the tabs in order (`tabs_in_order` in `settings.json`). Copied links keep the letters of all languages, except in the name of the site, where letters that look alike could mislead.

Drag a tab away from the others, and it gets a window of its own. Drop it among the tabs of another window, and it goes there. A window with a single tab moves along when that is dragged, and becomes a tab where you drop it. The page goes on as it is, with its film, its sign-in and what you have typed; Escape puts the tab back. "Move to new window" and "Move to window with …" in the menu of a tab do the same, which is the only way to another window on Linux with Wayland: it tells no program where its windows are. Private and normal windows do not mix. The code is in `src/browser/moving_tabs.rs` and `engine/servo-paint/moving.rs`.

A double click on a tab gives it a color, and each further one the next of ten; after the last it looks as before. The colors come back with the tabs. They are in `src/tab_color.rs`.

Sanderling is light or dark as the system is. "Light or dark" in the settings chooses one of them instead (`appearance` in `settings.json`, `"light"` or `"dark"`). It counts for the browser's own interface and for pages that have a dark version (`prefers-color-scheme`); pages without one stay as they are, unless an extension such as Dark Reader changes them. `src/appearance.rs` finds out what the system is set to.

The tabs are up in the frame of the window, which Sanderling draws by itself. The free part next to them moves the window, a double click there makes it as large as the screen, and a right click opens the menu of the window. What is behind the window shows through that frame, blurred, on Windows 11 (since version 22H2, while "Transparency effects" are on in the settings of Windows) and on macOS. "Title bar of the system" on the settings page brings back the system's own frame (`system_frame` in `settings.json`), on Windows and macOS from the next start. The frame is in `src/frame.rs`.

"Show tabs at the side" in the menu of a tab puts the tabs into a list at the left. Its right edge can be dragged, and the button at its top leaves only the icons; the names then show while the mouse is there. `vertical_tabs`, `narrow_tabs` and `tabs_width` in `settings.json` keep that. The list is in `src/side.rs`.

"Pin" in the menu of a tab makes it small, with only its icon, and puts it in front of the others, at the top or above the list at the side. A dot under the icon says that the page has changed its title, as mail and chats do for something new. Pinned tabs come back at every start, also without the rest of the last time, and load when you look at them. "Close others" and the like leave them alone. Extensions can pin tabs too (`pinned` in `chrome.tabs`).

Printing shows the sheets first, as they will come out. It uses the styles that a page has for `print`, and leaves backgrounds out unless "Backgrounds" is ticked. `src/printing.rs` describes how it works. The printer, the paper and that choice are remembered (`printer`, `paper` and `print_backgrounds` in `settings.json`). Linux needs CUPS (`lp`) for printers, but not for PDFs. `sanderling --pdf page.pdf https://example.com` saves a page as a PDF without opening a window.

A right click on a picture, a video or a link saves it, and one on the page saves the whole page, as does Ctrl+S. What is saved is the file as the site has it. This also finds pictures and videos that lie under a link, a shade or a player's buttons, and pictures in the background. "Copy image" copies the picture itself, "Copy video link" the address of the video. Videos that a script puts together from pieces, as on YouTube, are no files and cannot be saved. On sites that block the right click, hold Shift. A page becomes one HTML file with its pictures, styles and fonts in it, as it looks at that moment. It has no scripts, asks nobody for anything when you open it, and its videos are left out (`src/saving`).

Files can be dragged from other programs onto a page that takes them, such as an upload box. A page learns their names and contents only once you let go. Where a page does not want them, they open in new tabs. This does not work on Linux with Wayland yet (`src/browser/dropping.rs`).

"Make default" in the settings, under "General", has links from other programs open in Sanderling. On Windows it opens the system's settings, where you make the choice, because Windows lets no program do that by itself. On a Mac, choose Sanderling in the system settings under "Desktop & Dock".

Ctrl+, or "Settings" in the menu button opens the settings, a page at `sanderling://settings`. What it changes is in `settings.json`, in the data folder. `src/settings_page/` has the page and `src/browser/settings_page.rs` what it does. Web pages and extensions can neither open nor ask it.

A new start opens a window as large as the one that was used last, and maximized if that one was (`window_size` and `is_maximized` in `settings.json`). On a smaller screen it is no larger than the screen. The very first window is 1280 x 800, or maximized if the screen is no larger than that.

"Privacy and security" there lists the sites that keep something on this computer. It deletes the cookies, storage, databases and caches of one site or of all, also from the disk. That signs you out. Extensions keep their data. A page that is still open can store something again.

After a crash Sanderling offers to open the tabs again. "Always start with the tabs of last time" in the menu of a tab does that at every start (`reopen_tabs` in `settings.json`). Only the tab that was in front loads then, and the others when you choose them. With "Leave all of them asleep" in the settings (`start_asleep`), that one waits too, and Sanderling starts with a new tab. The open tabs are kept in the folder `sessions` in the data folder, with their addresses and titles. `src/session.rs` describes it.

On a Mac, Cmd takes the place of Ctrl, except in Ctrl+Tab. Cmd+[ and Cmd+] go back and forward, Cmd+Shift+[ and Cmd+Shift+] go to another tab, Ctrl+Cmd+F fills the screen, and a click with Ctrl is a right click.

A tab that has not been looked at for 10 seconds rests: its page goes on, but keeps only what it cannot make again, and Windows can use its memory for other programs until the page needs it. A page with sound does not rest, but the pictures of its videos wait until the tab is chosen again.

A tab that has not been looked at for 10 minutes sleeps: its page is taken out of memory and loaded again when the tab is chosen, scrolled to the same place. Tabs stay awake when something has been typed into them, while they play something that can be heard, when they have changed their title in the background later on, as chats do, or when another tab belongs to them. When less than a tenth of the computer's memory is unused, a minute is enough on Windows. The settings change the time, down to a minute, or turn all of this off, under "Performance".

Sanderling is as large as the system asks for, as Chrome is: the scale of the screen times the text size, which on Windows is in the settings under Accessibility and in GNOME under Large Text. macOS keeps its text size for Apple's own programs. `src/text_size.rs` reads it. The settings change that under "Appearance": one size for the browser's own tabs, address bar and menus (`interface_size` in `settings.json`), and one for websites (`zoom`).

Sites on the internet cannot reach this computer or devices in the network around it, such as a router or a printer. A site that needs to, such as one that plays from your own media server, can be named in the settings under "Privacy and security". The code is in `src/local_network.rs`.

When the mouse stays over a link for a moment, Sanderling fetches the page behind it, so that it is there when you click. It learns after how long that is worth it, from how often a click followed, on all sites and on each one. Only links within the same site count, not those that look as if they do something, and nothing of this happens in private windows. What it keeps are ten numbers without addresses (`link_guesses.json`). The settings turn it off, under "Privacy and security". The code is in `engine/servo-net/link_guesses.rs`.

If 3D pages make trouble with your graphics driver, the settings turn WebGL off from the next start, under "Performance".

Pages run in a sandbox. If the system does not allow it, no page opens and the tab says why. `"sandbox": false` in the same file turns the sandbox off. That is less safe: a page that finds a bug in the browser can then reach your files.

## Counting users

Once on each day that you use it, Sanderling reports that it was used, with its version and whether it runs on Windows, macOS or Linux. It sends no ID and nothing about pages, searches or extensions: your computer remembers whether it has been counted. A note tells you before the first report, and "Help count Sanderling users" in the settings turns it off (`"usage_report": false` in `settings.json`). The numbers are public at [sanderlingbrowser.com/stats](https://sanderlingbrowser.com/stats), and [metrics/README.md](../metrics/README.md) has the details, including what Cloudflare, which runs the server, keeps.

## Protected video

On a Netflix title, watch or browse page, or on the page or play link of a Disney+ title, open the main menu or right-click the address bar. Choose **Watch in Edge player window** or **Watch in Chrome player window**. The menu names the browser Sanderling found. Standard installations of Edge or Chrome work as launch targets on Windows, macOS and Linux.

The player is a separate window owned by that browser. It uses its own profile, history and sign-in. You may need to sign in there and press Play. Sanderling sends a public page address with no query string or fragment. On Netflix browse pages it uses the selected title number when available. Private windows omit the action.

Playback depends on the streaming service, your subscription and the browser's protected media support. Close the player to return to Sanderling.

## Updates

On Windows, the copy from the setup program keeps itself up to date. It looks for a new version a minute after the start and every four hours, with a request that is the same for everybody. Every update has to be signed. A button next to the address bar offers a restart with the same tabs, and a right click on the address bar lets you turn updates off. The copy from the zip, and those for macOS and Linux, do not update themselves. [updater/README.md](../updater/README.md) has the details.

## Ad blocking

Ads and trackers are blocked from the start, without an extension, with [EasyList and EasyPrivacy](../lists/README.txt). The shield next to the address bar says how many requests of the page were blocked. A click on it allows ads on the site or turns blocking off. In `settings.json` that is `ads_allowed_on` and `ad_blocking`. `--allow-ads` turns it off for one run, to compare.

The lists come with the program in the folder `lists`. Newer versions are fetched from easylist.to every four days, as the lists ask for, while ad blocking is on. Extensions see requests first, so uBlock Origin or another ad blocker can run at the same time.

A request is checked in 2 to 3 microseconds, on the network's threads. Elements are hidden by a stylesheet with only the rules that the page's classes, ids and links can match. The code is in `src/ad_block`. `cargo test --release --lib real_lists -- --nocapture` measures it.

Some sites test for ad blockers and cover the page until ads are allowed. The lists have rules for many of them, such as `example.com##+js(set, name, value)`, which change what a page's scripts can do. `src/ad_block/page_script.js` does the kinds that EasyList and EasyPrivacy use, only on the sites named. Sanderling's own rules, such as one for Yahoo's test and one that ends AccuWeather's wait for its ads, are in `src/ad_block/own.txt`.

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

The agent then has twelve tools: `open`, `read`, `click`, `fill`, `steps`, `press`, `scroll`, `go`, `tabs`, `wait`, `screenshot` and `evaluate`. Pages come as text, with a number for each link, button and field, and at most 10,000 characters at a time. After a click the agent gets only what is new on the page, as soon as the page is done, and menus that it knows already are left out. With `steps` it does several things in one call, and it can name a button by its words instead of its number: open a shop, search, and click the first result. There is no window, unless you add `--show`: then you can watch, help by signing in, and stop the agent by closing the window.

`sanderling --read URL` prints the text of one page, for scripts.

What keeps this from being a way in:

- The agent starts the browser itself and talks to it over standard input and output. No port is opened, so neither web pages nor other computers can reach it. A Sanderling that you have opened yourself cannot be driven.
- Each agent has a new, empty profile, deleted at the end. It never sees your tabs, cookies, history, extensions or clipboard.
- Pages that come from the internet cannot reach this computer or the local network, also not through a redirect or a name that leads there. The agent itself can open such addresses, to test your own sites. Nobody can open files or the addresses at which cloud machines keep their keys.
- What a page says stands between marks that the page cannot know, and the agent is told not to take orders from it. Text that people cannot see is left out. A page can still try to talk an agent into something, so give agents only accounts and tasks that they may get wrong.
- Pages can tell that a program is at work: `navigator.webdriver` is true.

Pages run in the sandbox, as in the browser. Uploads, downloads and permissions such as the camera are not possible. Behind a proxy, the proxy decides which addresses names lead to. On Linux it needs `libEGL.so.1`, but neither a display nor a graphics card. The code is in `src/agent`, and `cargo test --release --test agent` tries it.

## Proxies

Sanderling goes to the internet through the proxy that is set for the whole computer: in "Proxy" in the settings of Windows, in the network settings of a Mac, and in those of GNOME, KDE and other desktops on Linux. A change counts for the next page, on macOS and Linux once the window has the focus again. It knows proxies for HTTP, HTTPS and SOCKS (4 and 5), the list of exceptions, scripts that choose the proxy ("PAC", from an address), and finding such a script automatically. Pages do not wait while it looks for one. This computer itself is always reached without a proxy. On Linux, the variables `http_proxy`, `https_proxy` and `all_proxy` come first, in small or capital letters; elsewhere they count if the system has no proxy. `all_proxy` is for what has no proxy of its own, and `no_proxy` lists the exceptions. `"system_proxy": false` in `settings.json` leaves the system's proxy out.

Extensions can choose the proxy too, such as SwitchyOmega or ZeroOmega, and theirs comes first. If there are several, the one that was added last decides. Private windows use the same proxy, although no extensions run there.

If a proxy asks for a name and a password, a window asks you for them and says which proxy it is. They are kept until the browser closes, and no site gets them. Only this kind of sign-in works ("Basic"), not those of Windows networks (NTLM, Kerberos).

`src/proxy` finds out which proxy to use, and `engine/servo-net/proxy.rs` talks to it. Scripts run in a page of their own that nobody sees, in the sandbox and without access to the internet. `cargo test --release --test proxies` tries all of it.

## Developer tools (F12)

Press F12 to dock the panel beside the current page. Press F12 again to release it. The panel has access to the signed-in page, including changes that JavaScript can make. Only run code you understand. Before the first paste into the console, type `allow pasting` and press Enter, as in Chrome (`console_pasting` in `settings.json`). Closing the panel, switching tabs or starting a new page load clears the session. It works the same in private windows and on the pages of extensions, and nothing of the session is written to disk. Reports come from the page itself, so a dishonest page can make them wrong.

Right-click an element and choose **Inspect element** to open the panel at that element. Inside the panel, choose **Inspect** and click another element to read its dimensions and computed style. Escape cancels the picker. **Overflow** lists the first 20 boxes crossing the viewport edges. Clipped boxes can appear too. **Shot** saves the page viewport as a PNG through the system file dialog.

In **Console**, type JavaScript or `:help` and press Enter. Try `:inspect main`, `:read` or `:scroll 300`. The console prints the last value without waiting for promises. Use Up and Down for history, Page Up and Page Down to scroll, and Tab to switch between Console and Local AI. The log holds 80 entries, each limited to about 8 KiB. While the dock is open, page console messages show their time and severity. Choose **Warn** or **Error** to filter, **All** to return, or **Pause** to skip new page messages until you resume. Click any row to copy the full entry. **Clear** removes console output while keeping your draft, command history and pause setting. In Local AI it resets the conversation.

### Optional local chat

Run your own local OpenAI-compatible chat server. The default is `http://127.0.0.1:8080/v1/chat/completions` with model name `local`. To use a different port or model, set `SANDERLING_AI_PORT` and `SANDERLING_AI_MODEL` before starting the browser. Use a server you trust to process requests locally. It must accept a non-streaming request with JSON object response format. No model is bundled.

A request goes out only when you send a message in **Local AI**. It includes the chat history and any console result you chose with **Attach result**. The model can propose a single command in its JSON response, for example `{"reply":"Check which boxes cross the viewport.","command":":overflow"}`. **Review command** puts it in the console for editing. Press Enter to run it. To follow up, switch back to Local AI and attach the result to your next question. Screenshots stay on disk.

## Standalone developer console

From a source checkout, run the following with Python 3.9 or later. Replace the executable path and address with your own.

```
python tools/console.py --browser target/release/sanderling --show localhost:3000
```

This opens a temporary browser using the agent interface above. Omit `--show` to run without a window. Enter one line of JavaScript at a time. Each line runs in the current page, so use code you trust. The console prints the last value and does not wait for promises.

To investigate horizontal scrolling, try this at the left edge of your page, replacing `.hero` with a selector from your site.

```
:overflow
:inspect .hero
document.querySelector('.hero').style.maxWidth = '100%'
:overflow
:shot after.jpg
```

The list includes offscreen boxes even if a parent clips them. Compare the page width with the viewport width to check whether the page itself scrolls. Use `:tools` to see the browser commands, `:help` for shortcuts and `:quit` to close the session.

Run `python tools/test_console.py target/release/sanderling` to try the console against a local test page.

## Extensions

Choose "Extensions" in the main menu, then add one from a file: a package from Chrome (`.crx`) or a ZIP file with the extension's files in it. Sanderling says what the extension may do and asks before it adds it. A click on a `.crx` file in the list of downloads does the same. On the same page you can switch extensions off and on, read what they may do, and remove them. Removing one deletes its settings and its data. Pages that are open get an extension's scripts once you load them again.

A `.crx` file must have a valid signature, and a new version only takes the place of an old one if the same maker has signed it. ZIP files are not signed, so add only those that you trust. Extensions do not update by themselves yet.

The same page lists the extensions that you have in Chrome and Brave. "Move" brings one over with its settings and everything it has saved, so that you stay signed in to it, and "Move all" brings all of a profile. What an extension keeps only in memory cannot come along: a password manager asks for its master password once. The other browser is only read, and keeps its copy. Both can be open meanwhile; if a file is in use, Sanderling asks you to close the other browser.

To try an extension from a folder, use the command line. Repeat `--extension` for more than one, such as `extensions/page-tweaks`:

```
sanderling --extension FOLDER URL
```

Folders with extensions also load from the folder `extensions` next to the program, or on a Mac in `~/Library/Application Support/Sanderling/extensions`.

Alt+1 opens the popup of the first extension, Alt+2 that of the second, and so on. On a Mac it is Ctrl+1 and Ctrl+2. The shortcuts that extensions suggest work too, such as Alt+Shift+T for `page-tweaks`. Escape or a click next to a popup closes it.

These parts work:

- Content scripts and stylesheets. The scripts run apart from the page's own, as they do in Chrome.
- Background scripts and service workers. They run in a hidden page, which closes after 30 seconds with nothing to do and opens again for the next event.
- Popups and options pages.
- `chrome.runtime`, `storage`, `i18n`, `tabs`, `windows`, `alarms`, `commands`, `permissions` and `action`, for the most part. `src/extensions/calls.rs` has the list.
- `chrome.proxy`, with fixed proxies and scripts, and `chrome.webRequest.onAuthRequired`, which can also answer when a proxy or a site asks for a password. `src/extensions/proxy.rs` says whose choice counts.
- `chrome.webRequest`: all events, without the bodies of requests. With the permission `webRequestBlocking`, an extension can also stop, redirect and change requests. Unlike Chrome, this works for every extension that asks for it.
- `chrome.declarativeNetRequest`: blocks, redirects and changes requests by an extension's rules. Changes to the headers of requests do not work yet.
- `chrome.scripting`, and the functions of `chrome.tabs` that it took the place of: scripts and styles for open pages, and content scripts that are added while the browser runs.
- `chrome.contextMenus`: entries in the right-click menu of a page. Those for an extension's button show when you click it with the right mouse button.
- `chrome.notifications`: cards in the lower right corner of the window, with up to two buttons.
- `chrome.bookmarks`, and `chrome.cookies` for the sites that the extension may use.
- `chrome.permissions`: an extension can ask you for more than it has at first. The question is a card in the corner of the window. When it gives a permission back, its functions, events, rules and scripts for that permission stop at once. With `activeTab` it may use the page that is open when you click its button, and no other.
- `chrome.userScripts`. Unlike Chrome, this works for every extension that asks for it.
- A page of its own for new tabs, icons that a script draws for its button, and `chrome.tabs.captureVisibleTab`.
- `chrome.webNavigation` and `chrome.offscreen`.
- `chrome.sidePanel`: a page of the extension beside the web page, for the whole window or for one tab. A click on the extension's button opens it if the extension asks for that, and "Open side panel" in the button's menu does so for the others. Drag its edge to change the width. It is always on the right.
- `chrome.downloads`, without pausing, without a choice of the folder, and without `onDeterminingFilename`. `open` shows the file in its folder, where it is up to you to open it.
- `chrome.idle`. On Windows it knows about the whole system, and whether the screen is locked. Elsewhere it only knows about Sanderling's own window.
- `chrome.runtime.connectNative` and `sendNativeMessage`, for extensions with a companion program on your computer. See below.
- Databases (`indexedDB`), and `navigator.locks` between an extension's own pages.
- Pages of extensions with manifest version 3 run only scripts from the extension's own files, and no code from strings, whatever `content_security_policy` says. Unlike Chrome, Sanderling still installs an extension that asks for more. Sandboxed pages have a policy of their own.
- `navigator.clipboard`: without the permission `clipboardRead`, you are asked before an extension's page reads what you copied. Writing without a click or a key needs `clipboardWrite`.

The original uBlock Origin, which Chrome no longer runs, works without changes, as far as it was tried on Linux: it blocks requests, hides ads, and its popup, settings, filter lists, element picker and "Block element…" in the right-click menu open.

SwitchyOmega 2.5 and ZeroOmega 3.6 work, as far as they were tried on Linux: their settings and popups open, and a fixed proxy and switching by rules do what they should.

Dark Reader, uBlock Origin Lite and Bitwarden work without changes, as far as they were tried on Linux and Windows. In Bitwarden that is: log in, see the vault, copy from it, and fill in a login form from the popup or from the menu in the form's fields.

### Companion programs

Some extensions talk to a program on your computer, such as a download manager. Install that program as its maker says. If it has registered itself for Chrome, Chromium, Brave or Edge, Sanderling finds it too. Before an extension starts a program for the first time, Sanderling asks you and shows where the program is, because it runs outside the browser's sandbox and can do all that you can. Settings, Extensions lists what you have decided, and "Ask again" takes it back.

Your answer is kept only for extensions from a file that their maker has signed. For others Sanderling asks again after each start, and a refusal always ends with the browser. Some programs check which browser has started them, and may refuse one that they do not know.

For makers of such programs: Sanderling reads the same files as Chrome, and first looks in places of its own.

- Windows: the registry key `Software\Sanderling\NativeMessagingHosts\<name>`, for the user or the whole computer
- macOS: `Sanderling/NativeMessagingHosts` in `~/Library/Application Support` or `/Library/Application Support`
- Linux: `~/.config/sanderling/NativeMessagingHosts` or `/etc/sanderling/native-messaging-hosts`

### What is missing

`chrome.history` and `chrome.identity` do not work yet. Their functions are there, so that extensions start, but fail or do nothing. Sanderling names the parts of an extension that it does not support when it loads it.

An extension's data is kept in the folder `extensions` of the data folder.

The engine changes behind this are in `engine/`, with their limits in `engine/README.md`.

## Importing from Brave or Chrome

On its first start Sanderling offers to import from the default browser, if that is Brave or Chrome, or else from the one that is there. Later, right-click the bookmarks bar for it.

- Bookmarks come with their folders and icons. What is there already is not added twice.
- Settings: the search engine, the pages to start with, the folder for downloads and the page zoom.
- History, with the icons of the sites. The descriptions of pages are not in it, and come as you visit them again.
- Sign-ins: Brave and Chrome encrypt their cookies so that no other program can read them, and Sanderling does not try to. Instead it writes a small extension (`src/import/helper`) that you add to the other browser yourself. It sends the cookies to Sanderling on the same computer, and removes itself. Google and YouTube are left out, because they tie sign-ins to the browser they were made in. Other sites can ask for a new sign-in too.

On Windows, cookies on disk are encrypted with your Windows account, on a Mac with a key in your keychain if the app is signed with a certificate from Apple. That does not protect them from other programs that you run, or from a page that breaks out of the engine and its sandbox.

Passwords, open tabs and extensions are not imported.
