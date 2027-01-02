# Open problems

Things that we don't know how to solve yet, or do know and haven't done, for someone who would like to dig in. [Roadmap](Roadmap.md) says what matters most to users, and this page what is interesting to build.

Each has what we know, and where to begin. Security holes aren't listed here. Please [report those privately](https://github.com/sanderlingbrowser/sanderling/security/advisories/new).

## Large

### A first compiler tier
Between the interpreter and Cranelift, there is nothing. A page has to run scripts for a while before anything is compiled, so its start runs almost entirely in the interpreter. V8 has two more tiers in between.

A tier like V8's Sparkplug goes through the bytecode once and emits fixed pieces of machine code, without any register allocation. The shared frame makes this easier for us than for others. **What we know:** compiling sooner with Cranelift doesn't replace it. We have tried. Our estimate for the start of a React page is a quarter at best. **What speaks against it** is a second code generator that has to be right on two architectures. A cheap experiment would be to do it for a handful of instructions and to measure one framework. [Background](JavaScript-Compiler.md#the-open-question-a-first-tier)

### Barriers at the border
Generations and marking while the page runs both need a barrier for each reference that Servo's code stores in a structure. Servo runs SpiderMonkey's barriers, which don't say *which object* holds the reference. Without that we can only collect everything at once, and a game with 800,000 live objects stops for about 100 ms now and then. The start would be an audit of all places where Servo writes such references, or a type that makes the wrong kind of write impossible to compile. paragc has the rest. [Background](Garbage-Collection-and-Heap.md#why-every-collection-is-a-full-one)

### Smaller objects
An object takes 112 bytes. On one large video site, there were 443,000 of them after a collection, nearly half of them functions. Chromium needs less than half as much heap for them. Functions could share most of what they have, and be completed when somebody looks at their properties. Each field that moves touches the interpreter, the compiler, the caches and the collector.

### Animations off the page's thread
A pulsing dot wakes the script thread 60 times a second. The compositor of other browsers knows the animation's curve and runs it alone. WebRender can animate properties by a key, which we [use from the page's side](Painting-and-Frame-Pacing.md#what-must-not-depend-on-the-page) already. What is missing is to hand over the whole curve and to get back the current value when a script asks.

### Fewer layouts
Web apps ask for sizes in the middle of changing things, and each question means a layout. In Speedometer's news site tests, there are about 150 in each round. preview.27 made each of them [cheaper](JavaScript-Performance.md#speed-that-isnt-in-the-engine), not fewer. Layout is already limited to what has changed. But "what has changed" is coarse: a changed text invalidates the sizes of all its ancestors, although a box with fixed size could stop that.

### Moving to a newer Servo
Twenty-six crates, with changes in the most active files. The project hasn't done it yet. A tool that shows which of our changes touches which upstream change would help more than muscle. We have [counted](Working-on-the-Servo-Fork.md#a-rehearsal) how often both sides change the same file: about half of ours. [The plan](Working-on-the-Servo-Fork.md#moving-to-a-newer-servo)

### Drawing in a process of its own
[It is written](Processes-and-Sandbox.md#helpers-that-know-one-thing) and off. Try it with `SANDERLING_DRAW_APART=1`. What it costs per frame on real graphics cards is the question to begin with.

### The first scene without a graphics card
The shader of the [new tab](Scenes-from-Text.md#what-is-left) is prepared on the window's thread. On a computer without a graphics card that takes 6 to 7 seconds, and the window stands still. A second context on another thread, which shares its programs with the first, is where we would begin.

## Medium

### Hit testing and painting without the whole page
For each frame, and for each movement of the mouse, WebRender goes through all items on the page. With 50,000 elements it shows. A spatial index over the display list would help hit tests at once.

### 2D canvas on the graphics card
The canvas is drawn on the processor. vello has a version for graphics cards. Reading pixels back is the hard case, since many pages do that at unexpected moments.

### Walking live lists
`for (i = 0; i < list.children.length; i++)` over a list that changes in the loop takes quadratic time. With 5,000 rows it is seconds. Chromium keeps a cursor into the list and repairs it on changes.

### An HTML parser beside the script thread
Tokenizing can happen on another thread, as in Chromium and Firefox. html5ever's design separates tokenizer and tree builder. The difficulty is `document.write`, which puts new text into the middle.

### Compressed textures in WebGL 2
wgpu knows them. The work is the state rules, the checks of sizes, and saying correctly which ones the card has. [Background](WebGL-on-wgpu.md#what-works-and-what-doesnt)

### Predicting pipelines
Ours got [11 of 48](WebGL-on-wgpu.md#pipelines-and-why-games-stutter). Remembering per site which combinations were used last time would be right much more often. It needs a place on disk that says nothing about where someone has been, and something to throw old entries away.

### Data that exists twice
The text of a script is in the network cache, in the engine and in the source of each function. Bodies of answers wait in buffers. A shared, immutable text across the three would save megabytes on each large site.

### Real printing
Pages are printed [as pictures](Browser-Shell.md#printing-and-pdf). Layout in Servo knows fragments, and [columns](Web-Compatibility.md#columns) show how to cut them after layout. Pages of paper are another kind of column.

## Small, with a clear end

- `deleteDatabase()` should wait for other pages to close the database, and tell them.
- Methods of SVG text beyond `getNumberOfChars`, `getComputedTextLength` and `getSubStringLength`.
- Clips and masks in finding what is under the mouse in an inline SVG.
- Fonts that were removed from `document.fonts` are still used.
- `AudioWorklet`. The older `ScriptProcessorNode` is there.
- An analyser that gets the sound of a media element. Visualizers show a flat line.
- `chrome.windows.create` should open a window.

[engine/README.md](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md) lists the known limits of each part, and is always more complete than this list.

## Questions without an answer

- **Why do two boxes of text with round corners get coloured edges?** We believe that WebRender draws text with subpixels only where it is sure of an opaque background, and that round corners make it unsure in one place and not in the other. Nobody has checked.
- **How much does the sandbox cost on slow computers?** On ours it is lost in the noise.
- **What does it take to get as good on the Mac as on Windows?** That version is newer and less tested.
- **Which of our limits are wrong?** Many caches have sizes from measuring a few sites. [The table](Memory-Across-the-Browser.md#caches-with-limits)
