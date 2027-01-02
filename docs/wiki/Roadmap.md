# Roadmap

What we want to do, and in what order. [Open problems](Open-Problems.md) goes into the technical side of the same things. Nothing here has a date, and the order changes when users find something worse.

This page describes plans. Where work has begun but isn't in a public version, it is still a plan.

## Three steps

| Version | Means | Done when |
|---|---|---|
| **0.2** | A second browser for anyone, that needs neither a folder nor a settings file | The broken sites that we can fix are fixed, and it holds up in daily use on Windows, the Mac and Linux |
| **1.0 RC1** | Everything that 1.0 will have. After that, only repairs | The list below is done |
| **1.0** | The warning "not for banking" goes away | A candidate has held up for two weeks |

## Goals in numbers

| | Now | RC1 | 1.0 |
|---|---|---|---|
| Speedometer 3.1, on [one Windows PC](JavaScript-Performance.md#where-we-stand) | 11.6 (preview.28) | 10, reached | 15 |
| Of the 100 most visited sites, right on their first screens | 50, and 30 with flaws (preview.22) | 80 | 95 |
| Memory with one playing video | about 720 MB (preview.11), more on some computers | below 1,000 MB everywhere we measure | below 900 MB |

Speedometer reached the goal for RC1 with preview.28, as the median of three runs. For comparison, Brave gets 26 there. We don't plan to reach that with 1.0. The goals are what we believe is needed for a browser that doesn't feel slow.

## First: what stands between this and a daily browser

### 1. Complete the isolation
Decoding, WebGL and reading what servers send have processes of their own since preview.27. Drawing the finished page is what remains. [Background](Processes-and-Sandbox.md#helpers-that-know-one-thing)

### 2. Security that others have looked at
A review from outside. Continuous fuzzing of everything that reads foreign data. A clear process for reports, and quick updates on all systems. Without this, nobody should do their banking here, however good the rest is.

### 3. Web compatibility
Notifications, messages from sites and PDF files came with preview.32. What remains is a long list of small things. [What is missing](Web-Compatibility.md#what-is-missing)

### 4. Sites that break
Not features, but single sites, one after the other, from the rounds over 100 sites and from reports.

### 5. Memory
Tabs and films close to what established browsers need. [Where it goes](Memory-Across-the-Browser.md#what-is-left)

### 6. Stored secrets
What is on disk is [encrypted](Networking-Cookies-and-Storage.md#encrypted-on-disk) since preview.27. A place for passwords is missing.

## Then: what a full browser needs

- **Extensions**: request bodies, and a round of tests with accounts. [More](Extensions.md#what-is-left)
- **Developer tools**: debugging workers, and the missing parts of Chrome's protocol.
- **Media**: [calls](Media.md#calls) that hold up with real services, decoding on the graphics card on Linux.
- **Accessibility**: [it is there](Browser-Shell.md#screen-readers-and-the-keyboard) since preview.27. Now people who depend on it have to try it.

## The list for RC1

Besides the above:

- Forms in [PDF files](Browser-Shell.md#pdf-files-in-a-tab)
- Saving and filling in passwords
- [Passkeys](Networking-Cookies-and-Storage.md#passkeys) that have proved themselves with real keys and phones
- Portable mode, with all data in the program's folder
- Warnings about known phishing sites, without telling anyone where you go
- A limit on memory for each page
- Taking in a newer Servo

## After 1.0

Profiles, sync, translation, hardware video on Linux, phones, and perhaps protected video, if there is a way that we can stand behind.

[WebGPU](WebGL-on-wgpu.md#webgpu-which-is-off) is in the program and off. It goes on when it has run on enough graphics cards.

## What isn't planned

- **Our own search engine, wallet, or news feed.**
- **Going around robot checks.** We try to be a correct browser, and hope that this is enough.
- **A Chromium mode** for sites that don't work.

## How you can help

The most useful thing is a site that breaks, with a short description of what you see and what another browser shows. [CONTRIBUTING.md](https://github.com/sanderlingbrowser/sanderling/blob/main/CONTRIBUTING.md) says what to put in. The next is a measurement on another computer: a Mac, a laptop with a weak processor, Linux with a real graphics card.

If you want to write code, [Open problems](Open-Problems.md) is sorted by size.
