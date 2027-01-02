# The browser's own parts

Tabs, the address bar, history, windows, printing, settings: everything that isn't the engine. About all of it is in [src/](https://github.com/sanderlingbrowser/sanderling/tree/main/src).

## No toolkit, no HTML

Most new browsers draw their interface as a web page in their own engine. That is quick to write. It also means that the interface is as slow as the engine's start, takes memory like a page, and has a page's attack surface with a browser's rights. The other way is a toolkit, which brings its own look and size.

We draw the strip at the top, the lists and the menus ourselves, with [vello's CPU renderer](https://github.com/linebender/vello) and harfrust for text, both in Rust. [canvas.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/canvas.rs) paints a part *only when it changes*, and from then on it is a finished picture on the graphics card. While you read, the interface costs nothing. The page draws directly into the window below, without a copy in between.

What we gave up is everything a toolkit does for free: screen readers, spell checking in our text fields, input methods in all their variety. The first of these was the most serious. It took until preview.27 to [build it ourselves](#screen-readers-and-the-keyboard).

The settings page is an exception. It is a page, with an address of its own that only the browser itself can open, because forms with forty switches are what HTML is good at.

## Tabs

An empty tab has no page behind it and costs nothing. All tabs of a window share one drawing context.

**Dragging a tab to another window** without loading it again needed changes in the engine. In Servo, each page belongs to the painter of its window for life, and the keys of all of its images and fonts contain the painter's number. Now a page can [move to another painter](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint/moving.rs), and takes its things along. Films keep playing. The number inside the keys stays that of the first painter, so nobody may conclude from a key which window a page is in. That was the source of most faults here.

On Wayland a program doesn't know where its windows are. So tabs can be moved by menu there, but not dragged into another window.

## The address bar

It searches every page you have visited, by any part of title, address or description, while you type. The slowest search takes 0.8 ms with 10,000 pages, and 1.8 ms with 100,000. [history/index.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/history/index.rs) works like this:

- Pages are sorted by how much you use them. A visit counts half as much after 30 days. If every page's rank had to fade daily, the order would have to be computed again all the time. Instead, nothing fades, and *newer visits count more*, which gives the same order. So the list stays sorted.
- For groups of three letters, there is a table with one bit per page. For the words that you type, a few `AND` operations tell, for 64 pages at once, which ones can contain them. Only those are read.
- The search stops as soon as no page further down could beat what was found.

At 100,000 pages it takes about 48 MB, which is why there is a limit.

A completed address comes before a web search for the same letters. The search engine is Brave Search, set in one place and changeable.

### Searching from a page

Since preview.30, a right click on selected text offers to search for it, with whatever engine you have chosen. Selected text is always searched for and never opened, even if it looks like an address, since a search is what the menu promised.

For pictures the same menu offers Google Lens, whatever your search engine is, as it was the only one of those on our list that we found to take a picture's address. Google learns that address when you click, and not before. It then fetches the picture itself, and that decides [when the entry is there](https://github.com/sanderlingbrowser/sanderling/blob/main/src/address.rs): not for a picture on your own network, not for one that exists only inside the page, and not if the address has a password in it.

## Several windows, one browser

Normal windows are one process. What they share is in one place, and changes reach each window through one channel. If you start the browser a second time, the new process hands its link to the first and ends, since [the database belongs to one](Networking-Cookies-and-Storage.md#one-database).

**Private windows** are another process that doesn't know where the profile is. See [there](Networking-Cookies-and-Storage.md#private-windows).

### Profiles

Work and home, or several people, can have tabs, cookies, bookmarks, history, extensions and settings of their own since preview.33. There were two ways to build that. One is to teach every store, cache and window to ask whose it is, and a single place that forgets mixes two lives. But the browser already kept everything in one folder. So [a profile is a folder and a process](https://github.com/sanderlingbrowser/sanderling/blob/main/src/profiles.rs). That is about 700 lines and not a change to everything, and a mistake can't mix up cookies that aren't in the process.

- **The first profile is the old folder**, untouched. An older version finds everything in its place and doesn't see the others.
- **The price is memory.** A second open profile is a second browser.
- **It is a wall and not a lock.** Whoever can use your account on the computer can open every profile, and the settings say so.

A profile can have an avatar, a small moving figure made on your computer from words of your own. It shows no people, and [POLICY.md](https://github.com/sanderlingbrowser/sanderling/blob/main/policy/POLICY.md) says what else it doesn't draw. No such check finds everything. Three of them take about a minute on four processors.

## The window's frame

Tabs belong in the title bar, and each system has its own opinion on that.

- **Windows**: the window keeps its normal style, so that shadows, snapping and animations stay those of the system. We take only the area of the title bar, and tell Windows where our maximize button is, so that Windows 11 can offer its layouts there. The blur behind the tabs is the system's.
- **macOS**: a transparent title bar with an empty toolbar, whose only purpose is to make it higher. This toolbar swallowed clicks and drags, which nobody noticed until somebody tried to move a tab on a Mac.
- **Linux**: no system frame at all, with our own edges for resizing. A switch in the settings brings the system's frame back, on every system.

## Pop-ups

A page may open one window for each click or key, within five seconds. The clicked link itself always opens. The important part is who counts. The page's process could claim any number of clicks, so the *browser* counts those that it has passed on to the page. What the page says can only lead to a refusal. The ad lists know addresses of advertising windows, which are blocked even after a click.

The hard case is sign-in windows. They look just like pop-ups and often open a second late, when a server has answered. That is where the five seconds come from.

## Links for other apps

`mailto:`, meeting links, and sign-ins that return to a program on your computer all use addresses that aren't for a browser. Since preview.25 the browser hands them to the app that the system has registered.

This is a door from any web page to any program on the computer, so most of the code is about when it stays shut:

- **Some kinds never pass** ([outside.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-url/outside.rs)): what a browser handles itself, and what other browsers refuse as well, such as files, folders of other computers and script engines.
- **The user is asked each time.** The question names the site that asks, and the app if the system knows it. An "always allow" is left out on purpose for now.
- **The answer counts only after half a second of calm.** A page could otherwise make you click quickly in one place, and put the question there at the right moment.
- **A tab may ask once by itself**, and then once for each click or key, so that a page can't pester you. Frames of other sites always need a click.
- **The address never becomes part of a command line.** On each system it goes to the function meant for it, with every letter escaped that could end a quoted text ([other_apps.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/other_apps.rs)).
- **An agent never opens apps.**

The page stays where it is. In the network code, a redirect to such an address is answered with "no content", which a browser treats as "stay on the old page".

## Printing and PDF

Servo can't print. Writing a real print path, where layout breaks pages and the painter writes PDF commands, is a large project. What we have is a shortcut, and an instructive one:

1. The page is written out as HTML without scripts.
2. A hidden page opens the copy with the width of the paper and the styles for `print`.
3. It is cut into sheets where no line is cut through.
4. Each sheet is drawn at 300 dpi as a picture.
5. The PDF has these pictures, with *invisible* text and links in the right places. So one can search, copy and click.

It looks right since it is the same painter. The price is 0.7 MB per sheet, no real vector text, and neither `@page` nor headers. It will do until layout can break pages.

Never test this with a printer connected. A hidden test of ours once printed a blank page on a real one. `--pdf FILE URL` doesn't look for printers.

## PDF files in a tab

Since preview.32, a PDF file opens in its tab. [hayro](https://github.com/LaurenzV/hayro), a PDF reader in Rust, draws the pages. What we wrote is the part around it ([pdf/](https://github.com/sanderlingbrowser/sanderling/blob/main/pdf/src/lib.rs)) and the viewer.

**Where does a file from a stranger belong?** Not in the browser's process. It is read and drawn on a thread of the page's process, which is [locked in](Processes-and-Sandbox.md#the-walls). Nothing new passes between pages and the browser for it. Scripts and programs inside a file are never looked at.

**The viewer is a page**, in HTML and JavaScript ([dom/pdf](https://github.com/sanderlingbrowser/sanderling/tree/main/engine/servo-script/dom/pdf)). It belongs to no site, so the site that sent the file can't reach into it. What the file says goes into it as text only. Since it is a page, zooming, selecting, copying, printing and screen readers came for little.

**The text is a layer of its own.** The pages are pictures, and over each lies its text without being seen, so that one can select and find it. In a file with 500 pages, making boxes for all this text took 34 seconds and most of the memory. Now pages far from the window keep their text and get no boxes. All of it can be searched after 4 seconds, and the page's process takes 212 MB and not 489. These are single runs on a cloud machine with four cores.

**A site can still ask for a download**, and then gets one. Everything else that is a PDF file is shown.

We went through the 1,109 files that the project pdf.js has collected for its tests, four pages of each. About a dozen were refused as broken, one page couldn't be drawn, and nothing crashed. Missing are signatures, and showing the first pages while the rest is on its way. Printing makes a picture of each page, as [for other pages](#printing-and-pdf), and is slow for a whole book.

### Filling in forms

Since preview.33, forms can be filled in, saved and printed. The fields are ordinary HTML fields over the picture of the page, so typing, the Tab key and screen readers work as anywhere.

Saving was the harder part. One can change a PDF file by adding to its end. That is short, and it depends on the old file being in order, which many aren't. We [write a new file](https://github.com/sanderlingbrowser/sanderling/blob/main/pdf/src/form.rs) with everything that can be reached from the start of the old one. Then it doesn't matter how the old one was written, or whether it was locked. Each field also gets a picture of its text, so programs that know nothing of forms show it too.

To check this, we filled in all fields of 99 forms from the same collection, and read them back with another program. 685 of 688 values came back. The other three share their name with another field. Two things it doesn't do: a form's scripts never run, so sums aren't made, and a signed file stays as it is, since a change would break the signature.

## Spelling

Wavy lines under misspelled words, since preview.32. The first rule was there before the code: what people type doesn't leave their computer. So the dictionary is [in the program](https://github.com/sanderlingbrowser/sanderling/blob/main/src/spelling/mod.rs), about 190 KB for English as it is written in four countries.

- **Typing never waits.** The browser has the dictionary, and a page's process asks it about single words and remembers the answers. They come when they come. On Linux, a letter is seen after 7 to 8 milliseconds, with the check on or off.
- **The word that you are typing gets no line** until you go on. Otherwise every word is wrong until its last letter.
- **The page must not see any of it** ([spelling.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/document/spelling.rs)). Which words someone has added to their dictionary says something about them, and a page could find out by writing words and looking for lines.
- **A text where most words are unknown is in another language**, and is left alone. So are names, addresses, passwords and code.
- **Nobody types for a while?** Then the browser lets go of the dictionary. Reading it again takes about 20 milliseconds.

## Screen readers and the keyboard

A browser that draws its own buttons has nothing that a screen reader could read. It sees one large picture. This should have been there from the start, and wasn't.

The main decision was to treat *the keyboard and screen readers as one thing*. Whoever draws a part of the interface also says what is where ([parts.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/parts.rs)), and Tab, the arrow keys and Enter go through this list. The tree for screen readers is made from the same list ([interface_tree.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/browser/interface_tree.rs)). So nothing can be used in one way only, and whoever adds a button gets both or neither.

For pages, layout describes each element with its role, its name and its state. Names alone fill [a file](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/accessibility/names.rs), since a label can be anywhere in the document. [AccessKit](https://github.com/AccessKit/accesskit) speaks to the three systems. Two things to know if you work on it:

- **It costs nothing until somebody asks.** Pages are only told to describe themselves once an assistive program is there.
- **A page's process may send nonsense.** The library ends the program if a tree isn't sound, so the browser [puts everything together anew](https://github.com/sanderlingbrowser/sanderling/blob/main/src/browser/accessible/tree.rs), with its own numbers.

It has been tested with automatic checks, and not yet by people who use a screen reader every day. That is the feedback we need most. `:a11y` in the F12 console shows what a screen reader gets.

## Developer tools

Until preview.27, F12 was a console with some commands. Now it also has Elements, Network, Storage, a Debugger and Performance. There is an optional chat with a language model that runs on your own computer, and only on that.

There were three ways to get there: Servo's server for Firefox's tools, Chrome's tools over its protocol, or our own. We did the last one, and yet not alone. The panel is ours, drawn by the browser. But what stands [behind it](https://github.com/sanderlingbrowser/sanderling/blob/main/src/inspect/mod.rs) uses the names and shapes of Chrome's protocol, so the same code answers [Playwright and Puppeteer](AI-Agents.md#and-then-we-built-both-after-all).

**The page can't see it.** The part that looks at a document runs in an [isolated world](Hosting-the-Engine-in-Servo.md#isolated-worlds), as an extension's script does. The page can neither notice nor falsify it. The console's older commands are different, as they run among the page's own scripts, and a dishonest page can make them wrong.

**The debugger needs a new process.** A script that stands still blocks its thread, and with it every page of the process. An engine that can stop anywhere is also slower. So "Reload and debug" loads the page into [processes of its own](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-embedder-traits/debugging.rs), whose engine was made with a debugger. All others know nothing of it and run as fast as before. While a script stands still, its thread does nothing but answer questions, and never runs the page's code for an answer: getters are shown and not called.

**The profiler doesn't disturb.** An engine that counts each call runs different code than usual, and you measure something that doesn't exist. Ours [takes samples](https://github.com/sanderlingbrowser/sanderling/blob/main/js/servo/mozjs/src/engine/sampling.rs). About every millisecond, another thread asks for an interrupt, the same way as a page is told to stop, and the page's thread notes at its next safe point which functions run. The machine code stays as it is.

**When it's closed, it's free.** Each place that could record something looks at one flag.

Workers can't be debugged yet, and Cache storage isn't there.

## Counting users without knowing them

Someone who builds a browser wants to know whether anyone uses it. The usual way is to give each copy an id. [Ours](https://github.com/sanderlingbrowser/sanderling/blob/main/metrics/README.md) follows an idea of Brave's: the *copy* remembers whether it has reported today and this month, and sends only "first today", "first this month", "back after 7 days". The server adds these up, and can't link two reports. A note says so before the first one, with a button to turn it off.

It isn't anonymous in every sense. The company that runs our server sees network addresses as with any request, and the README there explains it.

## Crashes

If a page's process dies, the tab says so and offers to load it again. If the browser dies, the next start offers the tabs. A note about the crash stays on the computer. Nothing is sent by itself, which is good for privacy and bad for finding faults. We depend on people telling us.

## Memory used by sites

"Memory used by sites" in the menu opens a list of the open sites with the memory of their processes, since 0.2. The idea and the page are [by @Jahroots](https://github.com/sanderlingbrowser/sanderling/pull/30). It goes by site and not by tab, because that is the truth: tabs of a site can share a process, and any number for a single tab would be invented. It measures [only while the page is in view](https://github.com/sanderlingbrowser/sanderling/blob/main/src/memory_page/mod.rs). From there you can go to a tab, put it to sleep or close it, and a tab with something unsaved asks first. Which process belongs to which site comes from the engine, never from a page. Private windows are a browser process of their own, so this one knows nothing of them.

## The new tab

An empty tab asks how you are, and [makes a scene of the answer](Scenes-from-Text.md). Nobody has to answer. Typing goes to the address bar as ever, "Not now" is quiet until the next day, and a setting turns the question off.

One word there opens a small to-do list ([todo.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/todo.rs)). It is a file next to the settings and nothing else: no page, extension or agent gets it. What is done stays until the end of the day, so that it can be taken back.

## Before you leave

Pages can say that something on them isn't saved. Since preview.33 the browser asks before such a page goes ([leaving.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/src/browser/leaving.rs)). A page that may hold on to people will, so there are limits. It is heard only if you have clicked or typed in it, and one that doesn't answer within a second isn't waited for. Whoever closes the tab again means it.

## Telling us about a problem

So telling us should be easy. Since preview.31, "Report a problem…" in the menu and "Report it…" after a crash open a page that shows [the whole report](https://github.com/sanderlingbrowser/sanderling/blob/main/reports/README.md): what you write, the address of the page, the version, the system, whether ads were blocked, and the last lines of the notes about crashes, if there are any. You can take out all but the version and the kind of problem, and nothing leaves the computer before you press the button.

What it does *not* say matters as much:

- **The address** goes without what follows `?` or `#`, since that part often holds something personal. After a crash it is out until you put it in, as the report is then not about the site.
- **From a private window**, the report opens in a normal one and doesn't know the page.
- **If something is too long, it is refused** and not cut off silently. What you see is what is sent.
- **The server** takes a report only if it has exactly these fields. It notes the day and not the time, writes down no network address, and deletes reports after 90 days. The company that runs the server sees network addresses, as with any request, and the README says for how long.

## What is new

After an update, `sanderling://whats-new` opens once and says what has changed since the version that you had. The notes [are in the program](https://github.com/sanderlingbrowser/sanderling/blob/main/src/whats_new/mod.rs), so no server learns who has updated. The page can't ask the browser anything. A build for a release stops in its first minutes if nobody has written the notes, so nobody has to remember it.

## What is left

- **Screen readers in practice.** The caret in rich text boxes, text from stylesheets and the parts of date fields aren't told yet.
- **A page for history**, tab groups that people can make themselves, search in open tabs.
- **Translations** of the interface. It is English only.
- **Passwords**: saving and filling in.
- **Spelling in other languages than English.** The format is the common one, but each dictionary has a licence of its own.
- **Portable mode**: all data in the program's folder.
- **Real printing.**
