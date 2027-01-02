# Web compatibility

Whether sites work. This is the part that decides if someone keeps the browser, and it is where most remaining work is.

## Where we are

On 30 December 2026 we opened the 100 most visited sites with preview.22 on GitHub's Windows machines, each next to Edge. 50 looked and worked right on their first screens, 30 had flaws, 9 were broken, and 11 couldn't be judged, mostly because they demand proof that you aren't a robot. In the first of these rounds, two days earlier, it was 38, 34, 15 and 13. About ten sites change their verdict from one round to the next without any change on our side, so differences of a few mean nothing.

These numbers are our own. "Right" means that a script and a look at a picture found nothing wrong, not that somebody used the site for a day.

## Chrome is the specification

Servo is written from the standards, carefully. The web is written against Chrome. Mostly that is the same thing, and where it isn't, the standard loses. We didn't want to believe this at first, and learned it case by case:

- **`document.all`** has to be falsy although it is an object. A large video site's search page stayed empty because it tests for it.
- **`table-layout: fixed` with a width in percent** has, in Chrome, a preferred width of a million pixels. No specification says so. A booking calendar was one column wide without it.
- **The minimum width of a flex row** isn't what the specification computes. A news portal's columns lay on top of each other.
- **The height of a flex column** isn't either. The specification asks how far each item would like to grow. Then a list with `flex-basis: 0` that is meant to scroll makes its column as high as all of its contents, and nothing is left to scroll. In Chrome the column only adds up the sizes that its items start from. Since preview.31 [ours does too](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/flexbox/layout.rs), by leaving out about 150 lines that followed the specification. Of 1,200 flexboxes made up at random, 446 had some size that differed from Chromium before, and 67 have one now.
- **A `nowrap` line next to a float** stays there even if it doesn't fit, rather than moving below. In a mail client's list, every long subject dropped to the next line.
- **Line names of a subgrid** should determine how many tracks it spans. In Chromium they don't.
- **`webkitAnimationEnd`**, the old name of an event, is still what some libraries wait for. In one game no button worked after a pop-up had closed.
- **A strict assignment to a missing global**, told under [conformance](JavaScript-Conformance-and-Regular-Expressions.md#the-one-that-fails).

So the procedure for a broken page is: find the element, compare each size with Chromium, element by element, and find the first one that differs. Then find out whether we or the specification are at odds with Chrome. Only then read code.

## What we added

The full list is in [engine/README.md](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md). The larger pieces, and what each was made for:

| Feature | Why it couldn't wait |
|---|---|
| Container queries | A search engine sets its columns with them, and its results were hidden behind the sidebar |
| `:has()` | Everywhere by now |
| `mask-image` | Icons on most large sites are masks |
| `subgrid`, `@scope`, `:host-context()` | One AI chat's answers use all three |
| `text-overflow`, `line-clamp`, `text-wrap: balance` | Card layouts |
| `contenteditable`, rewritten | You couldn't click into the text field of any AI chat |
| Measuring text in SVG | Stock charts call `getBBox()` on their labels and stopped when it was missing |
| `Element.animate` and its objects | Libraries for page transitions |
| `foreignObject` | [Diagrams](Painting-and-Frame-Pacing.md#drawings-inside-pages) |
| `aspect-ratio` in both directions | Logos and tiles without a width |

preview.27 added the next row of large pieces: columns, `shape-outside`, scroll snapping and smooth scrolling, dragging things within a page, SVG's own animations, `@counter-style`, `:nth-child(… of …)`, `navigator.locks`, and shadows and filters in canvas. The limits of each are in the same list.

preview.28 brought [service workers](Networking-Cookies-and-Storage.md#service-workers), [cameras and calls](Media.md#cameras-microphones-and-screens), text from right to left, the Navigation API, anchor positioning, ruby, `offset-path`, scripts in inline SVG, and controls that a page draws itself. [Our results in the official tests](https://sanderlingbrowser.com/web-standards) show what is there and what is missing.

### Columns

Columns show how Servo's layout is built, because they need the one thing that it wasn't made for: a box in two places. [columns.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/flow/columns.rs) lays out the contents as one long column. Then it looks for places where they may be cut, between lines and between blocks, finds the smallest height that needs no more than the wanted number of columns, and moves the finished pieces over. A block that goes on in the next column is cut in two.

That works after layout and not during it, so it is small and has clear limits. Tables, flexible boxes and grids stay in one piece.

### `:has()` and container queries

Both break an assumption at the heart of style engines, that information flows down. With `.card:has(img)`, adding an image changes the style of an *ancestor*. With container queries, styles depend on layout, which depends on styles.

For `:has()`, Stylo already knew how to match, since Firefox has it. What was missing in Servo was finding the elements to look at again after a change. [has_selector.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/has_selector.rs) notes which kinds of change matter to any `:has()` rule on the page, so that a change that matters to none costs nothing.

For container queries, layout runs, sizes are compared, elements whose container changed size are styled again, and layout runs once more ([container_queries.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/container_queries.rs)). This normally settles in one extra round. A cycle is cut off after ten. An early version walked the entire page after each layout to find containers. In a large code editor that asks for sizes thirty times for each key you press, this alone took most of 2.5 seconds per letter.

Both are tested with pages that change themselves at random and are run in Chrome too, with all sizes compared.

### Anchors, or asking layout about itself

With anchor positioning, a menu says "below that button, or above it if there is no room". A style then depends on where something *else* ended up, so this is the same circle as with container queries.

Here it can be cut more elegantly. A box with `position: absolute` is laid out after everything else in the box that contains it, and nothing depends on it. So at that moment the anchors are already in their places. [anchor_positioning.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/anchor_positioning.rs) looks for them among the finished pieces, gives the menu a style with plain lengths, and lets the usual layout do the rest. If the result doesn't fit, the next of the fallbacks gets its turn.

### The direction of text

`dir=auto` takes its direction from the first letter that has one. That sounds simple, until a script changes a text a thousand times, and each change might turn the whole page around. So a change only [marks the element](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/element/directionality.rs). The direction is looked up once, before the next layout.

### Vertical writing

Japanese, Chinese and Mongolian can be written in lines from top to bottom. Servo had this switched off. Laying out everything a second time for vertical lines would have doubled the code. Ours turns the problem around, twice:

- **A line is laid out as before**, as if it were horizontal, and its text is painted in a space with a quarter turn. Only letters that stand upright in a vertical line, as Chinese ones do, are shaped from top to bottom.
- **A grid** is given to taffy, which knows only horizontal ones, as if its lines ran that way. What it answers [is turned back](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/taffy/line_relative.rs).

The hard part is where the two meet: a vertical box in a horizontal page. Its height is the length of its lines, which nothing in the usual order of layout knows at that moment. Form controls that stand upright are missing, and so are short numbers set across a vertical line.

### Editing

`contenteditable` is the least specified part of the web. Every editor library works around the browsers' differences, so a new browser has to behave like one of the known ones, not sensibly. Ours follows Chrome. We tested by typing into Quill, ProseMirror, Lexical, Slate, Draft.js and CodeMirror until they behaved. Some findings: React's editors need the `textInput` event that nobody documents any more. Lexical stops at every paste if `DragEvent` isn't defined, even though no one drags anything. The code is in `dom/document/rich_text.rs`, `editing.rs` and `edit_history.rs` in [servo-script](https://github.com/sanderlingbrowser/sanderling/tree/main/engine/servo-script/dom).

### Typing in large editors

A related story, since it shows how three faults hide each other. In a web based code editor with a large file, letters appeared 2.5 s after the key. The editor asks for the position of things about thirty times per letter, with small changes in between. After each of these small layouts, container queries walked the whole page. After any scrolling, each question rebuilt the whole tree of scroll areas. And because keys had priority over all other tasks, the messages and timers that the editor needed waited until you stopped typing, at which point everything ran at once. Now it is 0.3 s. Chromium needs 0.03 s, and most of what remains is the page's own script.

One key at a time never showed the fault in full. You have to type at the speed of a person.

### Letters that take more than one key

Japanese, Chinese and accents on a Mac have something in common. The letter isn't there when the key is pressed. An input method shows something for the time being, and the finished word comes later, as a message of its own. Up to preview.32, text fields of pages lost that last message, so the word vanished. It was repaired in preview.33, as were characters that need the Option key on a Mac, which [@fgvilches](https://github.com/sanderlingbrowser/sanderling/pull/31) found and mended. Who tests only with an English keyboard doesn't notice either.

### A mask for a number

Many forms put a phone or card number in order while you type: the script hears of a letter, and writes the whole text anew. Up to preview.33 some sites then missed the change and didn't save it. The same happened in some large text boxes. It is repaired in 0.2.

### Animations that stood still

The painter asked for the next frame only if the last one looked different. That saves work, and it is wrong: an animation can have two equal frames in a row, at its turning point or before it begins. If nothing else moved on the page, it stopped for good there. Something else nearly always moves on large sites, so few noticed. Since 0.2, a page says [whether it needs another frame](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md), whatever the last one looked like.

### New in the standards

0.2 brought several parts of the platform that are young or that Servo didn't have: menus and dialogs that [come and go with an animation](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/stylo/servo/animation.rs) (`@starting-style`), styles as [objects with units](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/css/cssnumericvalue.rs) (CSS Typed OM), the layout of formulas (MathML Core), [observables](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/observables/mod.rs), registries of custom elements for a part of a page, and ways to put HTML into a page that [clean it first](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/security/html_insertion.rs), also as a stream. [engine/README.md](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md) says for each what differs from the standard.

### Pasting with formats

Since preview.33, headings, lists, links and tables keep their look when they are pasted into an editor that leaves pasting to the browser. What comes from the clipboard was written by another site. So [only known elements, attributes and styles](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/clipboard/clean_html.rs) get through, and scripts, hidden text and tracking pictures don't.

## Acid tests

Acid2 passes, and Acid3 gives 100 of 100. The other large browsers give 96, because the web's rules have changed in four places since 2008 and they follow the new ones. We follow the old ones there, on all sites. That was a choice for the sake of a nice number, made knowingly, with no site known to be affected. We say so wherever the number appears. The four rules are in the [list of limits](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md).

The tests earned their keep in other ways. They found the [gaps between boxes](Painting-and-Frame-Pacing.md#whole-pixels) and a [realm fault](Hosting-the-Engine-in-Servo.md#realms-and-windows) in our JavaScript engine.

## Robot checks

Some sites use services that decide whether you are a person. A browser that nobody knows looks like a bot. What we do about it is to be correct: be a complete browser, answer honestly, and fix what is really broken. A box that a user clicks has to stay clicked, for example. What we don't do is go around a check. If a service decides that it doesn't want us, that is a conversation to have with the service.

Our own ad blocker caused some of the trouble. The filter lists block scripts of some companies that do both tracking and bot checks, so sites never got an answer and took everybody for a robot. Such checks are now let through.

## Finding faults before users do

- **A round of 100 sites** on 16 machines, next to Edge, comparing scroll height, words on the page, pictures that loaded, script errors and speed.
- **A page that changes itself at random**, with a seed. It finds crashes in layout within seconds and gives you the seed.
- **40 real sites checked for script errors** before a release. preview.19 went out with two faults that stopped a video player and froze a news site, because we had only looked at first screens. That check has existed since.
- **Real windows.** Pictures with several sizes vanished on a film site as soon as the window was resized. No automated test had ever resized a window.

## What is missing

In the order of how often sites stumble over it, by our estimate:

1. **Animations in SVG files** that are used as pictures.
2. **Dragging out of a page**, into another frame, window or program, and dragging selected text.
3. **`::first-line`**, parts of ruby and of masks, and a number of smaller selectors and properties.
4. **Sync in the background**, the part of service workers that is missing.

Beyond features there are single sites. If you want a task with a clear end, open one that you use, compare it with Chrome, and [report or fix](https://github.com/sanderlingbrowser/sanderling/blob/main/CONTRIBUTING.md) the first difference.
