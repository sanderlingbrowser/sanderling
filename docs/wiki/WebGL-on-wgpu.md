# WebGL on wgpu

WebGL gives web pages the interface of OpenGL ES. Browsers usually implement it with ANGLE, a large C++ library from Chromium, which checks shaders and translates everything to Direct3D, Metal or Vulkan. Servo uses parts of ANGLE and passes the calls to the system's OpenGL. Ours is written in Rust on top of [wgpu](https://wgpu.rs/), which speaks Vulkan on Windows and Linux and Metal on the Mac.

## Why not stay with OpenGL

The first builds drew through the system's OpenGL, as Servo does. Three things spoke against it. ANGLE is C++. OpenGL drivers on Windows vary a lot, and sharing pictures between one's own drawing and the painter needs extensions that some don't have. And OpenGL is a dead end on macOS, where it has been deprecated for years.

wgpu was the obvious layer to build on: Rust, used by Firefox for WebGPU, with a validation layer that has seen a lot of hostile input. What it isn't is similar to OpenGL. OpenGL is a big machine with global state, which you change one switch at a time. wgpu, like Vulkan and Metal, wants to know everything in advance, packed into immutable pipelines. Most of this page is about that gap.

## The pieces

```mermaid
flowchart LR
  page["Page's script"] -- "batches of up to 128 commands" --> thread["WebGL thread<br>servo-webgl"]
  page -- "shader source" --> checker["Checker<br>webgl/checker"]
  checker -- "checked source" --> thread
  thread --> state["OpenGL's state and rules<br>webgl/src"]
  state --> translate["Translator to naga<br>webgl/shader"]
  state --> wgpu["wgpu: Vulkan or Metal"]
  translate --> wgpu
  wgpu --> picture["Shared picture<br>webgl/picture"]
  picture --> painter["WebRender"]
```

### The checker

A shader from a web page is untrusted code for a graphics driver, and drivers aren't built for that. So its source is parsed and type-checked first, by the rules of GLSL ES, before anything else sees it. [webgl/checker](https://github.com/sanderlingbrowser/sanderling/blob/main/webgl/checker/src/lib.rs) does this in a single pass: it checks types while it reads and prints the shader again in a normalized form, with every name of the user prefixed, constants computed and unused functions removed. It stops at the first error and words it like ANGLE, since three.js looks for `ERROR: 0:LINE` to show the right line.

ANGLE was the judge while writing it. We compared 3.6 million calls of built-in functions with all combinations of types, 1.7 million shaders with random changes, and 931 shaders from libraries on npm. The rule was strict in one direction: ours must never accept something invalid that ANGLE refuses. In the other direction, we refuse a few invalid things that ANGLE lets through. There is one known exception, a `switch` that ends in `if (false) {...}`, which is harmless.

It is also about five times faster than ANGLE on the 128 shaders of a large game: 68 ms against 342. We didn't set out for that. It has less to do, as it needn't produce output for five different backends.

### The translator

[webgl/shader](https://github.com/sanderlingbrowser/sanderling/blob/main/webgl/shader/src/lib.rs) turns the checked source into naga's intermediate form, from which wgpu makes SPIR-V or Metal's language. It doesn't rely on the checker having been right. Both treat their input as hostile, because the step between them crosses from the page's process into the browser's.

What ANGLE does by rewriting the source, such as giving every variable a value at the start and limiting indexes to the array's size, is done here, or by wgpu itself.

### The state machine

[webgl/src](https://github.com/sanderlingbrowser/sanderling/blob/main/webgl/src/lib.rs) offers functions with OpenGL's names and has all of its rules: what is an error, what is ignored, what happens to a framebuffer whose texture was deleted while bound. Under it, everything is translated to wgpu objects at the moment of a draw.

Some differences needed thought:

- **Up is down.** OpenGL counts rows from the bottom, wgpu from the top. Turning each finished picture around would cost a copy, and textures drawn into and then read would be upside down in the middle of a frame. So pictures lie in memory as in OpenGL, bottom row first, and the *vertex shaders* turn y around when they draw. Everything else, scissors and reads included, uses OpenGL's coordinates as they are.
- **Triangle fans and line loops** don't exist in wgpu. They become indexed triangles and lines.
- **Vertex formats.** OpenGL allows three bytes per vertex at an odd offset. wgpu wants four-byte alignment. Such buffers are converted, and the result is kept for as long as the buffer doesn't change.
- **Lines and points** wider than one pixel depend on the system. The page is told what is available.

## Pipelines, and why games stutter

In OpenGL you link a program, set some state, and draw. Only at the draw does anyone know which program goes with which blend mode, vertex format and target. In Vulkan and Metal this combination is a pipeline, and making one means compiling the shader for the graphics card, which takes up to a tenth of a second. So the first draw with a new combination stops the page. ANGLE has the same problem, and so has every game that you have seen stutter when something new appears.

We tried to predict the combinations. Pages link most programs long before they draw with them, and similar programs are usually drawn in similar ways. [foresight.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/webgl/src/foresight.rs) takes the most similar program that has been drawn with, by the names of attributes and textures, and prepares pipelines for the new one on other threads.

It is a nice idea, and it's off. Of about 48 programs in our test game it got 11 completely right. The misses were spread over blend modes, culling, depth state and vertex formats, so there was no simple rule to add. A wrong guess leaves a pipeline that nobody uses, and those took 100 to 280 MB. On a real PC there were no fewer hitches. You can switch it on with `SANDERLING_WEBGL_FORESIGHT=1` if you have a better idea for the guess.

What remains is keeping pipelines, up to 2,048 of them, and offering `KHR_parallel_shader_compile`, so that a well-made page can wait until its shaders are ready.

## Getting commands across

A page in its own process sends its drawing commands to the browser. A game makes several thousand calls per frame. How they travel matters more than what they do.

- **Batches.** Commands are collected and sent up to 128 at a time. A call that needs an answer sends everything before it first.
- **No questions where none are needed.** `createBuffer()` returns an object. In a naive design, the page asks the WebGL thread for a name and waits. Now the page chooses the names itself. The same goes for making a context and resizing it.
- **Small uploads travel inside the message.** Every upload once made its own piece of shared memory. For the 300 small uniform and vertex updates of one game's frame, creating and mapping these took 3.3 ms, half of what a 144 Hz display leaves for a whole frame. Data of up to 4 KiB now goes along in the message, which takes 0.35 ms.
- **Limits.** If a page uploads faster than the graphics card takes it, memory piles up. So a script waits when 48 MB are on their way to the WebGL thread, and that thread waits when 64 MB are on their way to the card.

We also looked at whether to drop calls that change nothing. 12 % of a game's calls set something that was set already. Passing them on costs 1 to 2 % of the thread's time, so it isn't worth the code.

## Getting pictures to the screen

The WebGL thread draws with Vulkan, the painter WebRender draws with OpenGL. Copying each finished picture through main memory would take several milliseconds at full screen. On Windows and Linux the memory is shared through the extensions made for that. On the Mac it is an `IOSurface` ([webgl/picture](https://github.com/sanderlingbrowser/sanderling/blob/main/webgl/picture/src/lib.rs)).

There are up to three pictures in rotation: one being shown, one waiting, one being drawn. That is what lets the page prepare the next frame while the card still draws the last one. A thread of its own waits for the card, so that the WebGL thread needn't.

[Frame pacing](Painting-and-Frame-Pacing.md#frame-pacing) has the story of why, with all this in place, games still ran at exactly half the display's rate.

## A leak that wasn't one

For days we chased a leak. After a tab with WebGL was closed on Windows, the graphics memory of the process, as Windows shows it, stayed 16 MB higher, each time. We tried every way of sharing memory, wrote three test programs, and logged the order in which objects are freed. All of them were clean.

At last we watched the whole card with the vendor's own tool. Over fifteen closed tabs, Windows' counter for the process went from 77 to 1,050 MB, while the memory in use on the card stayed at 1.25 GB. The counter is wrong for memory shared between two graphics interfaces, a known fault that Microsoft has described. If you measure graphics memory on Windows, measure the card and not the process.

## What works, and what doesn't

WebGL 1 and 2 are available everywhere that Vulkan or Metal are. Contexts are always OpenGL ES 3.0 underneath. Missing:

- **Compressed textures** in WebGL 2, which many engines want for memory and loading time. This is the most useful thing to add.
- **`OffscreenCanvas`** can't have a WebGL context, so pages that draw in a worker can't.
- **Lost devices.** If the graphics driver restarts, contexts should be told and restored. We don't handle that well.
- **Most extensions.** `EXT_color_buffer_float`, `OES_texture_float_linear`, `KHR_parallel_shader_compile` and `WEBGL_debug_renderer_info` are there.

Since preview.27, all of this runs in [a locked-in process of its own](Processes-and-Sandbox.md#helpers-that-know-one-thing), so a fault in a graphics driver that a page provokes doesn't happen in the browser's.

## WebGPU, which is off

preview.32 has a first version of WebGPU in it, and pages can't see it. It stays off until it has run on many more graphics cards. Whoever wants to try it writes `"webgpu": true` into `settings.json`.

Servo has one, for an older wgpu than ours. Two versions of wgpu in one program would mean two of everything that talks to the graphics card. So [our crate](https://github.com/sanderlingbrowser/sanderling/tree/main/engine/servo-webgpu) is mostly written anew for the version that WebGL and the painter use. Three decisions:

- **A process for each process with pages.** It has the graphics driver and is locked in. If it ends, the page hears that its device is lost and can go on in the same canvas with a new one.
- **Commands travel in batches**, and the page names its objects itself, so it never waits for an answer ([messages](https://github.com/sanderlingbrowser/sanderling/tree/main/engine/servo-webgpu-traits/messages)).
- **Pages learn who made the card, and not which one it is.** They get one of a few sets of limits. The exact ones would be a good way to recognize a computer.

[Its known limits](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md#known-limits-of-webgpu) are in the engine's README. We have measured no speed that is worth telling.

For looking at a page: `SANDERLING_WEBGL_STATS=<file>` writes one line of JSON per second with frames, pipelines, uploads and graphics memory.
