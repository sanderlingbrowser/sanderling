# Painting, scrolling and frame pacing

How a page's boxes become pictures at a steady rate. In Servo, layout makes a display list, a flat description of what is on the page, and WebRender draws it on the graphics card in a thread of the browser's process.

## What must not depend on the page

A page's thread can be busy for a second. The painter is another thread, so whatever it can do alone keeps working.

**Scrolling.** The wheel moves the page without asking its scripts, unless the page has a listener that may prevent scrolling. Only pages with such a listener make the painter wait. Steps are smoothed into a glide ([glide.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint/glide.rs)). Touchpads are smooth already, but on Wayland it is up to each program to go on once the fingers are lifted. The same glide does that, starting as fast as the fingers were, until you do something else. The glide had one nasty fault. It takes its next step when a frame is painted. A step that changed nothing visible caused no paint, so scrolling stopped for good. Whoever drives an animation from paint events has to ask for the next one explicitly.

**Fades and movements.** Many pages have something that pulses for as long as they are open: grey boxes where content will be, or a dot next to "live". For each step, Servo computed styles, built a new display list of the *whole page*, and sent it to the painter. One news site used two and a half processor cores while nobody touched it.

Now, once an element's opacity has changed, it gets a name in the display list, and the next steps send only that name and a number ([fades.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/fades.rs)). [moves.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/moves.rs) does it for `transform`: layout compares the new tree of stacking contexts with the last one, and if only transforms differ, only those are sent. That news site went from 261 % of a core to 12 %, and sixty moving boxes on a long text from 15 to between 48 and 62 pictures a second.

Chromium and Firefox do the same in a more general way, with a compositor that runs animations by itself. Ours still wakes the page's thread for each step. That is fine as long as the thread is free.

## What isn't near isn't painted

Because the painter scrolls alone, a display list has to hold more than what can be seen. Servo put in everything. That is fine for an article, and terrible for a chat: with a long conversation beside the text field, each letter that you typed described the whole conversation once more.

Since preview.27, an element in the page with more than 8,000 pixels to scroll only gets what is less than 4,000 pixels away from the part that is shown. A new list follows before that runs out, when 2,000 are left ([scrolled_away.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/display_list/scrolled_away.rs)). Chromium does the same, with the same distance. Typing below a long conversation is several times faster with it. The page itself is still described in full.

The other half came with preview.28: changes that nobody can see. A banner that drifts far below the visible part, or a dot that fades inside a hidden box, had the whole list made anew for each frame. Now that waits until something is scrolled.

## What you read stays where it is

You read a page, a picture above loads, and the text jumps away. Since preview.29 it doesn't ([scroll_anchoring.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/scroll_anchoring.rs)). Before a layout, the engine picks a box near the top of each thing that is scrolled. After it, the offset changes by as much as that box has moved. It keeps up to eight candidates, since a page often takes the first one away in the same moment, such as the sign that says "loading".

We had thought of it as a nicety. In chats it is more. A chat loads older messages when you come near to the top, and puts them above what you see. Without anchoring, the offset stays, so you are *still* near to the top, now of the new messages. So the page loads more, until the whole history is there and what you were reading is gone.

## Animations that follow scrolling

`animation-timeline` lets a style move with the scroll position, such as a bar that shows how far you have read. Stylo's animations only know time. Instead of a second kind of animation, a timeline that follows scrolling is a clock that [lasts 100 seconds](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/stylo/servo/scripted_animation.rs), one for each percent, and scrolling turns it. Everything that works with time, such as easing, delays and several keyframes, then works with scrolling.

It runs in every frame, so it [looks at the last layout](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/animations/progress.rs) and never asks for a new one. Pages without such animations pay nothing.

## Views that flow into each other

With [view transitions](https://drafts.csswg.org/css-view-transitions-1/), a page says "I'm about to change", changes, and the browser shows one state flowing into the other: a small picture in a list grows into the large one on top. Since preview.30 that works within a page (`document.startViewTransition()`) and between two pages of a site (`@view-transition`).

Each element with a `view-transition-name` is painted into a picture of its own, and so is the rest of the page. WebRender already had snapshots, pictures that a scene paints and that later scenes can show, so nothing has to be read back from the graphics card. Then:

1. The old state is painted into pictures. The page's function that makes the change is called only *after* the painter says that they are done. Otherwise the change could overtake the picture of what was there before.
2. Nothing new is shown while the page changes itself, for four seconds at most.
3. The old and the new elements are matched by their names. For each pair there is a group with two pictures in it. The old one stays as it was. The new one is painted again in each frame, so what moves in it goes on moving.
4. Ordinary CSS animations move the group from one place to the other and fade the pictures over each other.

The standard describes these groups as pseudo-elements, such as `::view-transition-group(name)`. In ours they are real elements in a [closed shadow tree of the root](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/viewtransitions/viewtransition.rs), and their places are written as a small stylesheet. So styles, layout and animations needed to learn little that is new, and a page can restyle the transition with the usual rules. The one unusual thing is that this tree is shown *beside* the children of the root and not in their place.

Two elements with the same name, a window that changes its size or an element that disappears end a transition at once. The page then simply shows its new state.

A page may give a name to each row of a list with thousands. Then each row gets a picture, also those far below the window. So since preview.31 there is a [limit of 256 MB](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/viewtransitions/viewtransition.rs) for the old pictures and as much for the new ones. What is in the window gets its pictures first. The rest goes without, and its groups still move.

### From one page to the next

Here two pages have to overlap that otherwise never meet. When the first part of the new page's answer arrives, and the old page has the rule for it, [that answer waits](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/event_loop/page_transitions.rs) until the old page is painted into pictures. This may take a second at most, then the new page goes on without a transition. The pictures in turn wait for the first rendering of the new page, for four seconds at most.

It works only if both pages, and every redirect between them, have the same origin. Then both are on the same script thread, which keeps the pictures in between. A page without the rule waits for nothing, and neither does a reload.

One case is missing. A page that was [kept for going back](Page-Loading.md) is shown at once, without a transition.

## Scroll bars

For a long time there were none, which nobody expects of a browser. Now the page has them and everything in it that scrolls. They lie *on top* of the page and take no room, so layout needn't know about them. Layout only puts them at the right place in the order of things, with names instead of positions and colours, and [the painter](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint-api/scroll_bars.rs) fills these in. Scrolling or pointing at a bar therefore needs neither layout nor a new list. The price is that a page which reserves room for a wide bar of its own looks slightly different here.

## At most two frames on the way

After scrolling with the wheel on one test page, memory climbed from 0.6 to 2.1 GB within seconds and then slowly fell. The script on that page also scrolled in steps, and for every step WebRender was asked for a frame. It made all of them, late, and the finished ones piled up. Meanwhile the browser waited in a hit test, because the mouse was over the page.

Now at most two frames may be pending (`generate_frame` in [painter.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint/painter.rs)). Peak memory in that test fell from 773 to 340 MB, and the longest stop from between 3.8 and 7.5 s to 0.07 s. If something produces frames, there must be a limit on frames that nobody has seen yet.

## Frame pacing

A 3D game ran at 65 to 71 frames a second on a 144 Hz display, where Brave and Chrome reached 143. Its scripts took 10 ms a frame. That is too long for 144 Hz, which leaves 6.9 ms. But then you would expect around 90, and not just half the rate.

There were three faults, and all were about *when*:

- A finished picture waited for the start of the next display frame, in a case where that start never came because nobody had asked for it.
- The same picture was painted a second time just to trigger the next frame of the animation.
- If the signal to begin a frame arrived while the page was still waiting for its canvas, it was lost, so the page sat out a whole period.

To work on this without a 144 Hz display, we made the Linux build wait for a grid of 6.94 ms both before a frame and after presenting it. Without the second wait the fault didn't show at all.

| Script time per frame | Pictures per second before | After |
|---|---|---|
| 0 ms | 0 | 144 |
| 5 ms | 0 to 8 | 138 |
| 8 ms | 72 | 107 |
| 10 ms | 72 | 93 |

The first row surprised everyone. A page that needed no time at all showed nothing, since it always asked for its frame at the one wrong moment.

The second half of smoothness is the long frames. In games these came from collecting garbage, which [now waits longer](Garbage-Collection-and-Heap.md#when-to-collect-and-who-decides) while a page animates, and once from a small map in the corner. The game repainted it every hundred metres from an image that it scaled to 15,360 by 14,848 pixels, and we decoded and scaled the entire image each time. `SANDERLING_SLOW_STEPS=<file>` writes down every step of a page's thread that takes 20 ms or more, by name. That is how both were found.

## Drawing surfaces

WebRender draws shadows, blurs and round corners into textures first. Every one of these shared surfaces was 2048 by 2048 pixels, 16 MB, plus as much for depth, even if it held one small shadow. They now come in 512, 1024 and 2048 by need, go away when no frame has used them for 300 frames, and all of them go when the page has been still for some seconds. On one news site this saved 65 MB in the browser's process on Linux.

What remains is a texture atlas of 16 MB for glyphs and icons, which exists as soon as a page does.

## Whole pixels

On a display at 125 %, one CSS pixel is 1.25 real ones, and two boxes that touch in CSS may end up with a gap of one pixel between them. WebRender rounded to whole *CSS* pixels, which is only right at 100 %. We changed that to pixels of the display ([spatial_tree.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/webrender/src/spatial_tree.rs)). Then gaps remained in grids and flex rows, because layout stores positions in 1/60 of a pixel and rounds down in several places, so three thirds don't make a whole. Those are fixed in layout. The painter's rounding must stay exactly at one half, which Acid3 checks.

The lesson was about testing. Drawing something at one place proves nothing. Boxes have to be tried at many fractional positions and at several scales. The fault had shown on Macs but not on Linux only because fonts there are a little taller and moved everything by a fraction.

## Drawings inside pages

**Inline SVG.** Servo turned an inline `<svg>` into a `data:` address, loaded it like an image, and did so again at each change. An animated one never showed, because by the time a picture was ready it had changed again. Now a drawing belongs to its element and gets new pixels in place ([inline_svg.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/inline_svg.rs)). Lottie animations run on that, at the rate Chromium has with software drawing.

**HTML inside SVG.** `<foreignObject>` is how Mermaid labels its diagrams, which means that every diagram on GitHub had empty boxes. Such content now gets a layout of its own and is painted over the drawing ([foreign_objects.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/foreign_objects.rs)). That means it can't be *under* a shape or clipped by one, a known limit. The first version was pulled from a release: a page with 420 small SVGs, each with a `<style>`, had become 25 % slower on the second visit. The version after that costs nothing.

**2D canvas** is drawn on the processor by vello's CPU renderer. For many small operations that is competitive. For large scenes it isn't, and a graphics card version is one of the obvious next steps.

**resvg and tiny-skia**, which draw SVG, needed work for charts. Groups with opacity became layers of the size of the whole picture, which were then scaled as if they were photos. With layers as large as what is visible, a stock chart takes 4 ms and not 14.

## Flicker

When a page scrolled, advertisements in frames flashed. WebRender forgets all scroll positions with each new scene, and a frame's empty first scene was sent without them, so for one picture the whole page showed its top. The rule since: whoever sends a display list also sends all scroll offsets.

## What is left

- **Animations without the page's thread**, for smoothness while scripts run.
- **2D canvas on the graphics card.**
- **SVG** is drawn on the processor, including what lies outside the visible part.
- **Brighter colours (HDR) and wide gamut** aren't supported.
- **Hit testing and painting go through the whole page** for each frame. With tens of thousands of elements on a page, this shows.
- **Text**: words in rounded boxes can have colored edges next to neighbours with grey ones. Our guess, not yet checked, is that WebRender only allows subpixel smoothing where it can prove that the background is opaque.
