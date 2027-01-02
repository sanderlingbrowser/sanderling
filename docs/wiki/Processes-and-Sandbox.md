# Processes and the sandbox

A browser runs programs from strangers all day. This page describes how we keep a page away from the computer and from other sites' data if it takes over the code that displays it.

Two warnings. Nobody outside the project has reviewed any of this. And it is young: Windows has had the sandbox since the first preview, Linux and macOS since preview.5, and films, WebGL and the reading of what servers send have been locked in since preview.27. [SECURITY.md](https://github.com/sanderlingbrowser/sanderling/blob/main/SECURITY.md) says what we advise against using the browser for. If you find a hole, please [report it privately](https://github.com/sanderlingbrowser/sanderling/security/advisories/new) and not in an issue, and not on this wiki.

## Why Rust isn't enough

It is fair to ask why a browser in Rust needs a sandbox. There are several reasons.

- A JavaScript engine with a compiler writes machine code and jumps into it. No compiler proves anything about that code. If our compiler wrongly drops a check of an array's length, a page can read and write where it shouldn't, whatever language the compiler is written in.
- The engine, the garbage collector and the graphics code have a lot of `unsafe`.
- Drivers, video decoders and the system's font code are C and C++.

So we assume that a page *can* take over its process, and ask what it has then.

## The shape of it

```mermaid
flowchart TB
  subgraph browser["The browser's process"]
    ui["Window, tabs, settings"]
    constellation["Constellation:<br>which page is where"]
    gateway{{"gateway.rs<br>is this process allowed to ask that?"}}
    net["Which requests there are,<br>cookies, cache, connecting"]
    store["Storage"]
    paint["Drawing the finished page"]
  end
  subgraph a["Locked in: pages of example.com"]
    pa["HTML, styles, layout, scripts"]
  end
  subgraph b["Locked in: pages of example.org"]
    pb["HTML, styles, layout, scripts"]
  end
  subgraph helpers["Locked in: helpers"]
    dec["Decoders, one process<br>for each page process"]
    gl["WebGL"]
    read["Encryption, HTTP,<br>unpacking"]
  end
  pa -- messages --> gateway
  pb -- messages --> gateway
  gateway --> constellation & net & store & paint
  pa -- samples --> dec
  pb -- commands --> gl
  net -- open socket --> read
```

There is one process for each site, where a site is a registered domain, as in `example.com`. It parses, lays out and runs scripts. It can't open files, connect to anything, start programs, or see other processes. For everything else it sends a message to the browser.

## The walls

Each system has different tools, so there are three implementations in [sandbox/](https://github.com/sanderlingbrowser/sanderling/blob/main/sandbox/src/lib.rs). The common principle is to deny everything and to allow what turned out to be necessary.

**Windows** ([launch.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/sandbox/src/launch.rs)). The process is started in an app container without any capabilities, of the kind with even fewer rights that Windows calls LPAC. It belongs to a job that forbids child processes and ends everything when the browser goes. On top come the mitigations that Windows offers for a process. The most valuable one switches off `win32k`, the part of the kernel that manages windows. A large share of all known escapes from browser sandboxes went through it. The price is that nothing in a page's process may load `user32.dll` or `gdi32.dll`. A library that does this on its own kills the process at start with a bare error number, which has cost us a day more than once.

**Linux** ([linux.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/sandbox/src/linux.rs)). The process locks itself in before it hears of any page. It closes everything it inherited, gives up any way of getting more rights, shuts out all files with Landlock, and lets the kernel refuse all system calls outside a list with seccomp. We use no helper program with special rights and no user namespaces, which Chromium's sandbox needs, because Ubuntu now restricts the latter. Without Landlock, on kernels before 5.13, seccomp still refuses all files. Without seccomp there is no sandbox, and so no page.

**macOS** ([macos.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/sandbox/src/macos.rs)). A Seatbelt profile, as Chromium and Safari use. Apple calls the interface deprecated and offers nothing in its place for this case. It allows reading the system's frameworks and fonts and generating code.

### No sandbox, no page

If the system refuses one of these, no page opens, and the tab says why. An early version went on without protection and wrote a line to a log that nobody reads. A protection that fails silently is worse than none, since people act as though they had it.

### Testing walls

`sandbox/tests` has a program that tries to get out: open files, connect, start programs, reach the browser's process, use forbidden system calls. There are 17 ways on Windows and 41 on Linux. All have to fail, on real systems. This says that those doors are shut and nothing about doors that we don't know.

## The guard at the door

A locked-in process that can send any message to an almighty one isn't locked in. The engine's own code asks only for what is right, but a process that was taken over can ask anything. So every message is checked on the browser's side, in [gateway.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/gateway.rs), the most security-critical file that we have. Its head comment explains the rules and also what isn't checked.

The basic one is that a process belongs to the sites that the *browser* has put into it. It gets no cookies or storage of other sites, and can't speak in their name. What makes this work is that a page can't choose who joins it. A redirect to another site ends the load, and the browser starts it anew in the right process.

For people who work on the engine, this has consequences:

- **A new message from pages needs an entry in the gateway**, or it is dropped. This is by design, and the usual reason why something works in a test without processes and not in the browser. Run the tests in both ways.
- **A global variable set by the browser doesn't exist in a page's process.** Whatever a page needs to know travels with its start.
- **Messages on different channels arrive in any order.**
- **Claims about a click** are checked against clicks that the browser itself has passed on. [Pop-ups](Browser-Shell.md#pop-ups) and the clipboard rely on that.
- **A name isn't a right.** Messages name tabs, pages, drawings, states of the history. Since preview.33 the browser checks that each [belongs to the process](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/constellation.rs) that names it.
- **What a page may not have doesn't reach its process.** If another site hasn't allowed an answer, [it stays in the browser](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/kept_back.rs).
- **Handles and shared memory** go through the browser, which checks what they are. Memory that a page's process could still change or shrink is copied before use.

## Helpers that know one thing

A sandbox around pages leaves a question: what about everything that the *browser's* process does with foreign data? Until preview.27, that included decoding films, talking to the graphics driver for WebGL, and reading what servers send. Each of these now has a process of its own with as few rights as a page has. The interesting part is where to cut.

**What servers send** ([servo-net/apart.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net/apart.rs)). The obvious cut is "the network" as a whole, which is what Chromium has. We cut elsewhere, between *reading* and *deciding*. The helper does the encryption, HTTP, WebSockets and unpacking, which is where foreign bytes meet complicated code. It can't connect to anything. It asks for each connection, and the browser looks up the name, applies the filters, connects, checks the certificate, and hands over an open socket, and only to a site for which it has a request. Cookies, redirects and the cache stay with the browser as well. So whoever takes over the helper has a parser without a network, and not a network without rules.

**Decoders** ([remote.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/media/src/remote.rs)). Each page process has a decoder process of its own, so that two sites never meet in one. It starts with the first film and ends some time after the last. The page and its decoder talk to each other without the browser in between. The browser plays the sound, but decodes nothing. There is one exception: the decoders for VP9 and AV1 on Windows come from Microsoft's store and may refuse to run locked in. Then the browser's process still does it.

**WebGL** ([servo-webgl/apart.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-webgl/apart.rs)). A graphics driver is a very large program that wasn't made for strangers. One process has it for all pages, from the first context to a while after the last. Pages send their commands there directly, and the browser only hears which pictures are finished.

All three have the same rule, *nothing that comes from a helper is trusted*. A helper that dies takes its films, contexts or requests with it, and the next one that is needed starts a new process.

**The finished page** is the one that is missing. WebRender reads display lists, images and fonts that pages have made, and hands the result to the driver. A process for that is written ([servo-paint/apart.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-paint/apart.rs)) and off unless you set `SANDERLING_DRAW_APART=1`. It is harder than the others because every frame of every page goes through it, so whatever it costs is paid 60 times a second or more.

## What it costs

About 20 to 75 MB for each site, and at first a fifth of the loading time. Where did that go? One news site read `document.cookie` 174 times while loading. Within one process that is a lookup. Between two it is a question for which the page waits. The same was true for `localStorage`, the size of the screen, and fonts. An answer is now kept for the rest of the current task, during which it can't change for the page anyway. That left 30 questions, and the difference in loading time vanished in the noise: 3.47 s with the sandbox and 3.48 without.

As a rule: count the questions for which something waits. How long each one takes hardly matters if there are few.

## Pages that ask to be alone

Web apps that want to use several cores on the same data, such as photo editors and programs compiled from C++, need shared memory (`SharedArrayBuffer`). The large browsers took it away in 2018. With shared memory, one thread can count while another one works, and that is a clock precise enough to find out what lies elsewhere in the same process. The way back, which all of them agreed on, is that a page gets it only when *nothing foreign is in its process*.

A page asks for that with two headers. `Cross-Origin-Opener-Policy` cuts the tie to the windows that opened it or that it opens. `Cross-Origin-Embedder-Policy` allows only content that has agreed to be embedded. Since preview.25 we keep both, and pages that set them get `crossOriginIsolated`, shared memory and WebAssembly threads. Other pages don't.

Two things made it interesting:

**The answer comes too late.** Only when the server's answer arrives does anybody know that this page wants to be alone. By then a process has been chosen, and it may hold other pages of the site. Asking the server again for a new process would be simple and wrong, as it might have been a form. So the network code keeps the answer, the browser starts another process, and the answer [is handed over there](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net-traits/opener_policy.rs). The server is asked once.

**Who decides.** [What each page's server has said](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-net-traits/page_policies.rs) is noted and compared in the browser's process. A page isn't asked whether it is isolated. It is told.

In the engine's code for the web's interfaces, a function that takes a buffer refuses shared memory unless it was written for it. If it was, it copies the bytes first, because another thread may change them between two looks.

Missing are the `Report-Only` forms, `<iframe credentialless>`, and sending shared memory through a `MessagePort`. If pages have no processes of their own, no page is isolated.

## Compiled code and its memory

The JavaScript compiler needs memory that is first written and then run. Windows can forbid this for a process, and we can't switch that on without giving up the compiler. Chrome has the same conflict. It could be solved by compiling in another process, at some cost for each function.

## Reviews that we do ourselves

Security work here means going through what goes wrong in other browsers. For each published hole in Chrome that was used in attacks, we ask whether something like it is possible in ours. We attack our own engine with random programs and compare it with V8, and since the fixes came quickly we publish them quickly, sometimes several previews in a day. Details of holes stay out of the release notes until people had time to update.

None of this replaces a review by somebody else.

**A scan by a machine.** We also let Daybreak, an automated AI review, look for faults in preview.20, preview.22 and preview.30. It found 10, 58 and 37, some of them counted more than once. The [release notes of preview.33](https://github.com/sanderlingbrowser/sanderling/releases/tag/v0.1.0-preview.33) list all of them that are repaired, and the version that did it.

The most useful lesson is about [the guard](#the-guard-at-the-door). All five findings of the scan of preview.30 that are rated High, and 25 of the 37 altogether, are about one case: an attacker has already taken over the process of a page. The browser then believed too much of what it said. We had checked who may send *which kind* of message, and too seldom whether the thing it was about belonged to the sender. All five are repaired in preview.33. Four of the 37 are open, none of them High.

Two more scans followed, of preview.33 and of 0.2 before its release, with two and three findings. The [notes of 0.2](https://github.com/sanderlingbrowser/sanderling/releases/tag/v0.2.0) have them, and also what we found ourselves. Seven are open now, five Medium and two Low. Three lessons from them, all repaired in 0.2:

- **A question must not be answerable by accident.** When a site wanted to open another app, we asked first. But an Enter that was meant for the page counted as "Open". The question was right, and the key was already on its way. Now Enter alone opens nothing.
- **A click has to belong to somebody.** A page may save several files after you have used it. We had counted any click or key, even on the browser's own buttons. Now only what happens in the page itself counts.
- **A name in a question is a promise.** A box that asks something carried the name of the page, also when a frame of another site had opened it. Such frames can't open these boxes any more, as the standard says.

A scan by a machine is no replacement for people who look at it.

## What is left

- **Drawing the finished page still happens in the browser's process**, with the driver of the graphics card. The README says this openly. [The process for it](#helpers-that-know-one-thing) exists and isn't switched on.
- **A review from outside**, and continuous fuzzing of everything that reads foreign data.
- **The sandbox on older kernels** hasn't been tested. On ARM it runs on GitHub's machines since preview.29.
