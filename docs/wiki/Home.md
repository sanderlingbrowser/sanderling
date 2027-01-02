# The Sanderling wiki

Sanderling is a web browser written in Rust. It builds on the [Servo](https://servo.org/) engine, with a JavaScript engine and a WebGL of its own. This wiki is for engineers who want to know how it works, **why** it was made this way, what we tried that failed, and what is still to be done.

It assumes that you know how to program and have some idea of what a browser does. It doesn't assume that you know Servo, or Rust in depth.

If you want to *use* Sanderling, read [the README](https://github.com/sanderlingbrowser/sanderling/blob/main/README.md) and [the guide](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/guide.md) instead. For the story in shorter pieces, there is [the blog](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/blog/README.md).

> **State of this wiki:** it describes 0.2.0 and is updated daily. [What changed](Changelog.md). Numbers are our own, mostly from single computers, and nobody outside has checked them. Like most of the code, the text was written by Claude, Anthropic's AI, under the direction of one person. If something is wrong, please [say so](https://github.com/sanderlingbrowser/sanderling/issues/new/choose).

## Where to begin

**You have twenty minutes.** [Architecture](Architecture-Overview.md), then the [decision log](Decision-Log.md).

**You have an evening.** Add [Origins](Origins-and-the-Choice-of-Servo.md), [One hundred percent Rust](One-Hundred-Percent-Rust.md), [Page loading](Page-Loading.md) and [What did not work](What-Did-Not-Work.md).

**You write compilers or runtimes.** [Front end](JavaScript-Front-End.md), [compiler](JavaScript-Compiler.md), [garbage collection](Garbage-Collection-and-Heap.md), [conformance](JavaScript-Conformance-and-Regular-Expressions.md), [performance](JavaScript-Performance.md), [hosting in Servo](Hosting-the-Engine-in-Servo.md).

**You work on graphics.** [WebGL on wgpu](WebGL-on-wgpu.md), [painting and frame pacing](Painting-and-Frame-Pacing.md), [media](Media.md).

**You care about security.** [Processes and the sandbox](Processes-and-Sandbox.md), [networking, cookies and storage](Networking-Cookies-and-Storage.md), [AI agents](AI-Agents.md).

**You want to change something.** [The Servo fork](Working-on-the-Servo-Fork.md), [measuring](Measuring.md), [open problems](Open-Problems.md).

## All pages

### Why it is as it is
| | |
|---|---|
| [Origins, and why Servo](Origins-and-the-Choice-of-Servo.md) | The options on the first day, and what Servo gives and lacks |
| [One hundred percent Rust](One-Hundred-Percent-Rust.md) | Each C and C++ part, what replaced it, and what the claim doesn't mean |
| [Decision log](Decision-Log.md) | 52 decisions with their costs, and those still open |
| [What did not work](What-Did-Not-Work.md) | Experiments with a negative result |
| [Staying small](Staying-Small.md) | The size of each release, what fills it, and the rules against it |
| [Release history](Release-History.md) | What each preview taught us |

### How it fits together
| | |
|---|---|
| [Architecture](Architecture-Overview.md) | Parts, processes, threads, and the life of a frame |
| [Working on the Servo fork](Working-on-the-Servo-Fork.md) | How changes to Servo are kept |

### JavaScript
| | |
|---|---|
| [Front end and interpreter](JavaScript-Front-End.md) | From text to bytecode, shapes, inline caches |
| [The compiler](JavaScript-Compiler.md) | One tier on Cranelift, and why it never has to rebuild a frame |
| [Garbage collection and the heap](Garbage-Collection-and-Heap.md) | Marking, sweeping, and when |
| [Conformance and regular expressions](JavaScript-Conformance-and-Regular-Expressions.md) | test262, and the one test that fails |
| [Performance](JavaScript-Performance.md) | What made it faster, and where the time goes |
| [Hosting the engine in Servo](Hosting-the-Engine-in-Servo.md) | SpiderMonkey's interface without SpiderMonkey |

### Pages
| | |
|---|---|
| [Page loading](Page-Loading.md) | From the click to the finished page |
| [Painting, scrolling, frame pacing](Painting-and-Frame-Pacing.md) | Smoothness, and how it is lost |
| [Web compatibility](Web-Compatibility.md) | Chrome as the specification, and what is missing |
| [WebGL on wgpu](WebGL-on-wgpu.md) | OpenGL's state machine on Vulkan and Metal |
| [Video and sound](Media.md) | A player on the system's decoders |

### The browser
| | |
|---|---|
| [Processes and the sandbox](Processes-and-Sandbox.md) | Walls, and the guard at the door |
| [Networking, cookies, storage](Networking-Cookies-and-Storage.md) | Who may see what |
| [Memory across the browser](Memory-Across-the-Browser.md) | Everything outside the JavaScript heap |
| [Ad blocking](Ad-Blocking.md) | 140,000 rules in two microseconds |
| [Extensions](Extensions.md) | Chromium's interface on another engine |
| [AI agents](AI-Agents.md) | The MCP server inside |
| [The browser's own parts](Browser-Shell.md) | Tabs, profiles, PDF files, history search, screen readers, developer tools |
| [Reading, listening and focus](Reading-and-Focus.md) | Read Mode, Listen Mode and Focus Mode, with models on your computer |
| [Scenes from text](Scenes-from-Text.md) | How the new tab turns an answer into a landscape |

### Making it
| | |
|---|---|
| [Build and releases](Build-and-Releases.md) | Profiles, records, packages, updates |
| [Measuring](Measuring.md) | How we fooled ourselves, and what helps |

### What comes next
| | |
|---|---|
| [Roadmap](Roadmap.md) | Three steps to 1.0 |
| [Open problems](Open-Problems.md) | Sorted by size, with starting points |

[Glossary](Glossary.md)
