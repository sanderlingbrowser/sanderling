# Page loading

Fast page loads were the first goal of this project. This page is about what happens between a click and a finished page: what we moved forward, what we moved out of the way, and which clever ideas gave nothing.

A piece of honesty first. In the comparisons that we filmed, Brave and Chrome still finish first on most sites. Where we are close or ahead, it is mostly on the time until something shows.

## Where the time goes

For a typical news page over a fast connection, roughly:

1. The connection and the server's answer, which we don't control, though we can start it earlier.
2. Stylesheets and scripts arrive, which block drawing.
3. Scripts run, for as long as everything else together.
4. Styles and layout, several times over.
5. Pictures and fonts arrive and show.

When we began, the largest losses weren't in any of those steps. They were *between* them. Something was ready, and waited for somebody who was busy with something else.

## Waiting behind scripts

A page's thread in Servo handles messages in turn. If a picture arrives while a script runs for 600 ms, the message "picture has arrived" stands in line for 600 ms, although the picture has long been decoded and nobody needs the script for showing it. On one large news site, pictures arrived after 80 ms and were seen 760 ms later.

Most of our early gains came from taking such things out of the line:

- **Picture data goes from the network threads straight to the image cache**, and the painter's key for it is fetched ahead, so the page's thread has nothing to do with it.
- **Pictures and fonts that have arrived are picked up when the page is next drawn**, although the messages about them are still waiting.
- **A page that is busy with scripts is drawn at least every 200 ms**, between two tasks. Neither this nor the item before helped by itself. Together, one site's logo came after 0.1 s and not after 0.6 to 0.8 s in the bad half of visits.
- **Small SVG files are drawn during layout**, and not on another thread whose answer then waits in line. On one site this gave 170 ms.
- **Web fonts are unpacked on the thread pool.**

For the same reason, `localStorage` needs care. Each read used to ask the browser's process and wait. What a page reads now stays known for the rest of its task.

If you look for such a thing, the sign is a long time with a nearly empty profile. Whoever waits doesn't show up in a profiler.

## Asking in the right order

All files of a page are known after the first glance at its HTML. If you ask for all of them at once, sixty pictures share the connection with the one stylesheet without which nothing can be shown.

[page_order.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/page_order.rs) holds pictures back until the stylesheets have arrived, or 3 s have passed, and then the scripts, or 0.5 s. The first two pictures go at once, since one of them is probably the large one at the top. Requests also carry a `Priority` header, but that only helps where the server cares and never between two servers.

Other rules of that kind:

- **One HTTP/2 connection per server.** The library that we use opens a connection for each request that finds none free, and learns only then that the server speaks HTTP/2 and one would do. A page with 200 pictures made 200 connections. Now one goes ahead and the others wait to see what it finds ([preconnect.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/preconnect.rs)).
- **A stylesheet from Google Fonts** starts a connection to the font server at the same moment, as the fonts are always there.
- **Fonts are loaded once some text needs them**, as in other browsers. Servo loaded all.
- **Lazy pictures** wait until they are near the visible part.
- **The same file is never fetched twice**, when the first scan and the page itself both want it. That sounds obvious. It needed rules about how long a file without any cache headers may be kept "for the page that asked early".

In December, with recorded pages at 60 ms and 20 Mbit, these took one large news site from 5.8 to 2.3 seconds and another from 6.1 to 2.5. Chromium took 2.4 and 2.3 there.

## The first view, in one piece

It is easy to win a race to the first pixel and annoy everybody. A page that shows its text, then shifts it for a font, then again for a picture, feels slower than one that arrives 50 ms later in one piece.

So when you go to another page, the old one stays on the screen until everything that can be *seen* of the new one is ready (`HeldPage` in [webview_renderer.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint/webview_renderer.rs)). The page reports after each drawing whether its visible part is complete. There are three limits:

| Limit | For |
|---|---|
| 500 ms | the new page has nothing to show at all. Chrome has the same |
| 100 ms more | something can be shown, but fonts are missing |
| 50 ms more | only pictures are missing. They have their places already, so nothing will jump |

A click, a key or the wheel ends the wait. The same is done for frames inside a page, such as an advertisement that replaces itself, which used to blink white.

The numbers are what makes this honest: 98 % of the picture was complete at the same time as before, the first change came 30 to 200 ms *later*, and the number of visible steps went from 5 to 3. We noted it as "calmer, not faster".

One thing was left out on purpose. We could show an old copy of the page at once and replace it when the new one is there. It films well, and it lies to the person who clicks on something that is no longer there.

## Before the click

### On pressing the button

Between pressing and releasing a mouse button pass 80 to 100 ms. The page behind a link is fetched on pressing. The answer is used once, within five seconds, or thrown away. Addresses that look as if they do something, such as signing out, are left alone, and so is everything while an extension watches requests, since it would see a request that never becomes a page.

Every such request creates an obligation. An early page hasn't been opened. Whatever reacts to a page being requested, such as the ad blocker or extension rules, must know the difference (`is_early_page`). At each merge we look for new places.

### On resting over a link

People stay over a link for some tenths of a second before they click. Fetching at once whenever the mouse crosses a link wastes the server's time and the user's data. Fetching late gains nothing.

[link_guesses.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/link_guesses.rs) learns when it is worth it. For several lengths of time between 40 and 400 ms, it counts how often a click followed when the mouse stayed for that long. A page is fetched after the shortest of these at which at least a quarter were opened, and never if there is none. The counts fade, so it follows changes in habit. A site's own counts take over as they grow.

It only works within one site, never for links with parameters, and never in private windows. What is kept on disk is ten numbers that say nothing about where you were. With a server that takes 0.2 s to answer, the time from pressing the button to the new page fell from 0.77 to 0.62 s.

### On preparing the whole page, which is off

Fetching a page early saves the way to the server. Most of the wait after a click is the work that comes then. So there is an experiment that loads the whole page out of sight, in a tab that nobody sees, and the click only has to show it ([next_page](https://github.com/sanderlingbrowser/sanderling/blob/main/src/next_page/mod.rs)). The idea isn't new, and other browsers prepare pages too. Ours is off. Who wants to try it writes `"prepare_pages": true` into `settings.json`.

Here a small model guesses whether a click comes, from the movement of the mouse. It has 142 numbers, and was trained on public recordings of 120 people. Where the link is on the page and how large it is added nothing, and so we left that out.

| On those recordings | Clicks that found their page ready | Pages prepared for nothing, per click |
| --- | --- | --- |
| The rule above, by time over the link | 69 % | 0.25 |
| The model | 98 % | 0.28 |

From the press of the button until text shows, with a server that answers after 0.2 seconds, medians of three: a long encyclopedia article fell from 975 to 550 ms, and a page of documentation from 308 to 193. Preparing the article cost 1.2 seconds of processor time and 104 MB.

**A page that nobody has opened must not do anything.** This was most of the work ([prepared.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/prepared.rs)). Only plain links within the same site count. The cookies that the page gets are its own, nothing it loads goes into the cache, and whatever could change something on a server waits for the click. Without one, all of it is thrown away. Requests say what they are, with `Sec-Purpose: prefetch;prerender`. There is one such page at a time, for at most 30 seconds, and none on battery, where data costs money, or with less than 2 GB of free memory.

To turn it on, it has to prove itself outside of recordings. The gain is real and so is the cost: a page for nothing with every fourth click.

### On finishing the last page

One process without any rights waits for the next site ([a spare process](Processes-and-Sandbox.md)), which saves about 30 ms on Linux for 7 to 15 MB. And WebRender compiles its most used shaders while there is no page yet ([warm_up.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/webrender/src/renderer/warm_up.rs)). Without that the first page waits for them, for 0.1 s with a warm driver cache and up to seconds without.

## The second visit

The cache on disk had a fault that taught us to test with *full* caches. For every file that a page wanted, the old code summed up the sizes of all entries, to decide whether something had to go. SQLite had to read the whole file for that. With an empty cache this took nothing. With 200 MB in it, a second visit took 3.1 s and not 1.3. All our benchmarks started with an empty profile.

Sizes are now in memory ([disk_cache.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/disk_cache.rs)), and we have a script that fills a cache with 200 MB before measuring.

Stylesheets had a similar one. Any change to any stylesheet made every element compute its style anew, and one news site inserts six while loading. Now the engine looks at which elements the changed rules could match. If you ever see a page keep an old style after a script changed a rule, look there first.

## Ideas that gave nothing

- **Remembering what a page needed last time.** We noted per site which files and servers a page had used, and asked for them while the server was still working on the HTML. A first run seemed to show 0.1 to 0.3 s. Sixteen more visits each way showed nothing. On a second visit the files are in the cache anyway, and what takes time is our scripts and drawing.
- **Skipping layouts while only fonts are missing.** No gain.
- **SIMD or graphics card decoding for images.** Decoding was 4 % of the time and already parallel. Conversion and upload were under 1 %. We did make the WebP decoder about 30 % faster, but nobody notices.
- **Never collecting garbage during load.** One site finished later that way, with 150 MB more.

## What is left

- **Scripts.** For most slow sites that we have looked into, what remains is plain running of JavaScript, usually React putting its page together. See [JavaScript performance](JavaScript-Performance.md#the-start-of-a-page).
- **Repeated styles and layouts** during load.
- **Links with parameters** could be fetched early when a page like it was opened before without harm.
- **HTTP/3** isn't there.
- **The HTML parser** builds the tree on the page's thread. Chromium and Firefox parse ahead on another.
