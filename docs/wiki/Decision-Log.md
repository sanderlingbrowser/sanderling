# Decision log

The larger decisions in short: what we chose, what we didn't, what it cost, and what would make us think again. The pages linked at the end of each have the long version.

A decision is only written down once something depends on it. "Chosen" means that it is in the public code.

## Foundations

### 1. Build on Servo
**Instead of** changing Chromium, or writing an engine. **Because** it is the only Rust engine that shows real pages, with an architecture made for several processes. **Cost:** years of missing web features to catch up on, and our own copies of its crates. **Again if** Servo's direction and ours made merges impossible. [Origins](Origins-and-the-Choice-of-Servo.md)

### 2. No C or C++ compiled in
**Instead of** Rust with well-proven C libraries. **Because** it was the goal of the project, and "Rust" with a C++ engine for scripts inside would have been a label only. **Cost:** a slower JavaScript engine for now, and a lot of code that we have to maintain ourselves. **Not claimed:** faster, smaller, or free of unsafe code. [One Hundred Percent Rust](One-Hundred-Percent-Rust.md)

### 3. Grow our JavaScript engine from j8
**Instead of** SpiderMonkey (C++), Boa (which has no compiler to machine code), or one from nothing. **Because** j8 had a design modelled on V8, a compiler, and good conformance to start from. **Cost:** the largest single amount of work in the project. **Again if** another Rust engine became clearly faster. [Front end](JavaScript-Front-End.md)

### 4. Keep SpiderMonkey's interface around it
**Instead of** changing Servo's bindings to our engine's own interface. **Because** several hundred thousand lines of Servo call that interface, and each merge would conflict. **Cost:** a layer that imitates the peculiarities of another engine. **Again if** the layer ever shows up in profiles. [Hosting the engine](Hosting-the-Engine-in-Servo.md)

### 5. Changed copies of crates, not a fork of Servo's repository
**Because** untouched crates cost nothing and differences are visible. **Cost:** traits shared between crates pull more crates in. **Again** at the first move to a new Servo version, which hasn't happened yet. [The fork](Working-on-the-Servo-Fork.md)

### 6. Nothing goes upstream
**Because** Servo doesn't take contributions made with AI, and we respect that. **Cost:** we carry everything alone. **Again if** the projects change their rules.

## JavaScript

### 7. Cranelift for machine code
**Instead of** j8's own code generator, or LLVM. **Because** it is written in Rust, built for this, used by Wasmtime for untrusted code, and runs on Apple silicon too, which j8's own didn't. **Cost:** it is slow for this purpose, 20 to 39 ms for a busy function. [Compiler](JavaScript-Compiler.md)

### 8. An interpreter and one compiler that share a frame
**Instead of** four tiers and deoptimization, as in V8. **Because** much of what goes wrong in browser engines goes wrong there. Our machine code keeps the function's state where the interpreter has it, so there is nothing to translate when a guess fails. **Cost:** functions run in the interpreter for longer than in other browsers, which is felt at the start of pages. **Again:** a first, quick tier is the most likely next large step. [The open question](JavaScript-Compiler.md#the-open-question-a-first-tier)

### 9. Full collections only
**Instead of** generations, which all fast engines have. **Because** they need a barrier at every place where Servo's code stores a reference, and one forgotten place frees an object in use. Without barriers, that whole class of faults can't exist. **Cost:** pauses grow with the heap. Marking on several threads and collecting while idle hide most of them. **Again if** somebody goes through all places where Servo writes such references. [Garbage collection](Garbage-Collection-and-Heap.md#why-every-collection-is-a-full-one)

### 10. Follow V8 where it differs from test262
**Because** a site broke that worked in every other browser. **Cost:** one of 54,111 tests. [Conformance](JavaScript-Conformance-and-Regular-Expressions.md#the-one-that-fails)

## Graphics and pages

### 11. WebGL on wgpu
**Instead of** ANGLE (C++) or the system's OpenGL. **Cost:** an emulation of OpenGL's state, and guessing about pipelines. [WebGL](WebGL-on-wgpu.md)

### 12. A checker for shaders of our own, that never accepts more than ANGLE
**Because** whatever goes on from there reaches a graphics driver. **Cost:** a few valid oddities are refused. [The checker](WebGL-on-wgpu.md#the-checker)

### 13. Wait for a calm first picture
**Instead of** showing whatever there is at once. **Because** jumping pages feel slower than late ones. **Cost:** 30 to 200 ms until the first change, which looks bad in benchmarks that count only that. [The first view](Page-Loading.md#the-first-view-in-one-piece)

### 14. Never show an old copy as if it were the page
**Because** people click on what they see. **Cost:** a trick that would have won every speed film. [Page loading](Page-Loading.md#the-first-view-in-one-piece)

### 15. Learn when to fetch a page before the click
**Instead of** a fixed time, or never. **Cost:** some requests for pages that nobody opens. A site where this is often in vain is left alone. [Before the click](Page-Loading.md#before-the-click)

### 16. Follow Chrome, not the specification, where they differ
**Because** pages are tested in Chrome. **Cost:** some uneasiness, and less of the variety that we are in favour of. [Web compatibility](Web-Compatibility.md#chrome-is-the-specification)

### 17. Old rules for Acid3
**Because** 100 is a nice number. It is the one decision here without a technical reason, and it says little about real sites. **Again** as soon as one site breaks because of it. [Acid tests](Web-Compatibility.md#acid-tests)

## Safety and privacy

### 18. A process for each site, with the browser as guard
**Instead of** a process per tab. **Because** what has to be kept apart is sites. **Cost:** 20 to 75 MB for each. [Processes](Processes-and-Sandbox.md)

### 19. No sandbox, no page
**Instead of** a warning. **Cost:** the browser is useless on systems that refuse it. [Processes](Processes-and-Sandbox.md#no-sandbox-no-page)

### 20. Proven assembly for encryption
**Instead of** Rust without exceptions. **Because** proofs beat purity here, and it takes half the time or less. **Cost:** we have to explain it. [Encryption](One-Hundred-Percent-Rust.md#encryption)

### 21. Agents get an empty profile and no port
**Instead of** the DevTools protocol. **Later:** for tests there is a port, if you ask for one, with an empty profile too. [AI agents](AI-Agents.md#and-then-we-built-both-after-all)

### 22. Third-party cookies stay allowed, trackers are blocked
**Instead of** blocking them all. **Because** sign-ins on many sites still need them. **Cost:** privacy, wherever a tracker isn't on the lists. **Again** when partitioned cookies are common. [Cookies](Networking-Cookies-and-Storage.md#cookies)

### 23. Count copies without identifying them
**Instead of** an id, or not counting. **Cost:** numbers that anyone could falsify, and that can't be looked at in detail. [Counting users](Browser-Shell.md#counting-users-without-knowing-them)

## Product

### 24. Built-in ad blocker, on from the start
**Instead of** leaving it to extensions. **Cost:** we get the blame when a site breaks, and must decide about each rule of our own. [Ad blocking](Ad-Blocking.md)

### 25. Use the system's video decoders
**Instead of** shipping some. **Because** of patents, and since they use the graphics card. **Cost:** formats differ between computers. [Media](Media.md)

### 26. No DRM
**Because** it is a closed program that would need its owner's approval. **Cost:** no Netflix in our own window. [Media](Media.md#no-protected-video)

### 27. Our own interface, drawn on change
**Instead of** HTML or a toolkit. **Cost:** accessibility had to be built by hand, and came late. [The browser's own parts](Browser-Shell.md#no-toolkit-no-html)

### 28. redb for all storage
**Instead of** SQLite, RocksDB, or our own files. **Cost:** no SQL to look into a database, larger files, and one process per file. [Storage](Networking-Cookies-and-Storage.md#one-database)

### 29. Early previews, with a list of what is wrong
**Instead of** waiting until it is good. **Because** real computers and real sites find faults that we don't. **Cost:** the first impression. The warning not to use it for anything private stays until somebody else has reviewed it.

### 30. Ask before every link that opens another app
**Instead of** remembering a yes for each site. **Because** any page can lead to such a link, and what is in it goes to a program that may trust it too much. **Cost:** one more click for each meeting. **Again if** people start to click it away without reading, which would make it worthless. [Links for other apps](Browser-Shell.md#links-for-other-apps)

### 31. Cut the network between reading and deciding
**Instead of** one process for the whole network. **Because** the reader then has no network, and what decides only sees what was read already. **Cost:** a message for each connection and each certificate. [Helpers](Processes-and-Sandbox.md#helpers-that-know-one-thing)

### 32. No key, no encryption
**Instead of** a key in a file beside the data. **Because** that would only look like protection. **Cost:** nothing is encrypted on a Linux desktop without a keyring, and we have to say so. [Encrypted on disk](Networking-Cookies-and-Storage.md#encrypted-on-disk)

### 33. Read a new format one version before writing it
**Instead of** converting at once. **Because** an update that fails must be able to go back. **Cost:** every such change takes two releases. [Encrypted on disk](Networking-Cookies-and-Storage.md#encrypted-on-disk)

### 34. Our own developer tools, with Chrome's protocol inside
**Instead of** Firefox's tools by way of Servo's server, or Chrome's own. **Because** the panel fits the browser, and the code behind it serves Playwright too. **Cost:** six tools to maintain, each less complete than the originals. [Developer tools](Browser-Shell.md#developer-tools)

### 35. Extensions update from the Chrome Web Store
**Instead of** leaving that to the user. **Because** an extension with a hole is worse than Google knowing its name. **Cost:** exactly that. There is a switch. [Extensions](Extensions.md#files-and-where-they-come-from)

### 36. Calls in the page's process, sockets in the browser's
**Instead of** all of it in one place. **Because** what strangers send is then unpacked behind the wall, and the page can only reach those who have agreed. **Cost:** each packet crosses between two processes. [Calls](Media.md#calls)

### 37. Service workers as threads of a page's process
**Instead of** a process for each. **Because** they belong to the same site and may do no more than its pages. **Cost:** a worker that should wake without any page needs more than this. [Service workers](Networking-Cookies-and-Storage.md#service-workers)

### 38. Keep compiled scripts on disk, for two weeks at most
**Instead of** compiling every day anew, or keeping them for good. **Because** it saves work on sites that are opened often, and a limit in time ends whatever a dishonest process may have left. **Cost:** the second visit takes more work, and pages don't open sooner. **Again if** a laptop's battery shows no difference. [On disk](JavaScript-Compiler.md#on-disk)

### 39. Extensions may control pages, and a bar says so
**Instead of** refusing `chrome.debugger`. **Because** assistants for the browser are built on it. **Cost:** an extension can act as you on the pages it controls. That is why the browser names it as long as it does. [Extensions that control pages](Extensions.md#extensions-that-control-pages)

### 40. The parts of a view transition are real elements
**Instead of** something that only layout and the painter know. **Because** the page may style and animate them like anything else, and that machinery exists. **Cost:** every piece of code that walks the page must leave out a tree that stands beside it. [Views that flow into each other](Painting-and-Frame-Pacing.md#views-that-flow-into-each-other)

### 41. Ask every site not to sell data, from the start
**Instead of** a switch that one has to find. **Because** it breaks nothing by itself, and few people would ever find the switch. **Cost:** one more header with every request. It is settled for each page, so that requests and scripts agree. [Asking not to be sold](Networking-Cookies-and-Storage.md#asking-not-to-be-sold)

### 42. Reports are sent by people, never by the browser
**Instead of** sending crashes automatically. **Because** a report can hold what someone was reading, and only they can judge that. **Cost:** most crashes stay unknown to us. [Telling us about a problem](Browser-Shell.md#telling-us-about-a-problem)

### 43. Two downloads for Macs, not one for both
**Instead of** a universal app. **Because** everybody would fetch twice as much, with every update too. **Cost:** people have to know which processor they have. Who picks the one for Intel by mistake gets the right one with the next update. [Each system](Build-and-Releases.md#each-system)

### 44. A relay of our own for messages from sites
**Instead of** using the one of another company, or leaving push messages out. **Because** it learns when somebody gets messages, and we can only promise things about our own. **Cost:** a server that must keep running. [Messages from sites](Networking-Cookies-and-Storage.md#messages-from-sites)

### 45. The location comes from the system or not at all
**Instead of** asking a service on the internet that knows the wireless networks around you. **Because** it would know where all our users are. **Cost:** on some computers, pages get no location. [What a site may do](Networking-Cookies-and-Storage.md#what-a-site-may-do)

### 46. PDF files are read where pages are
**Instead of** a viewer in the browser's process, or the system's program. **Because** a file from a stranger deserves no more trust than a page. **Cost:** the viewer can use nothing that a page couldn't. [PDF files in a tab](Browser-Shell.md#pdf-files-in-a-tab)

### 47. Models run on the computer and are fetched when they are used
**Instead of** a server with a larger model, or a larger installer. **Because** it would know what people read and work on, and most people won't use each of them. **Cost:** small models know less, and the first use waits for a download. [Models](Reading-and-Focus.md#models-that-are-fetched-when-they-are-used)

### 48. A profile is a folder and a process
**Instead of** several people in one browser process. **Because** what isn't in the process can't be mixed up. **Cost:** two open profiles take about the memory of two browsers. [Profiles](Browser-Shell.md#profiles)

### 49. Focus Mode asks and doesn't block
**Instead of** a list of forbidden sites. **Because** the same site has both work and play, and a model is sometimes wrong. **Cost:** it stops nobody who doesn't want to be stopped. [When in doubt, say nothing](Reading-and-Focus.md#when-in-doubt-say-nothing)

### 50. How somebody feels is never written down
**Instead of** keeping it, to know people better over time. **Because** how somebody feels is nobody's business, and what isn't stored can't leak. **Cost:** the new tab begins anew each day. [Understanding the answer](Scenes-from-Text.md#understanding-the-answer)

### 51. Scenes are descriptions and not pictures
**Instead of** a collection of photographs or films. **Because** a description is small, sharp on every screen and new each time, and it can't do anything. **Cost:** seconds of work for the graphics card, and a poorer picture without one. [Scenes from text](Scenes-from-Text.md)

### 52. Memory is shown by site and not by tab
**Instead of** a number for each tab. **Because** tabs of a site can share a process, and the number would be invented. **Cost:** with five tabs of one site, it doesn't say which one is heavy. [Memory used by sites](Browser-Shell.md#memory-used-by-sites)

## Open

Not decided yet, with the arguments so far:

- **A first compiler tier.** [Arguments](JavaScript-Compiler.md#the-open-question-a-first-tier)
- **Moving to a new Servo**, and when.
