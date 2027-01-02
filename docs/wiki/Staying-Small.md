# Staying small

Within a day, preview.33 and 0.2 brought a reading voice, a mode that turns stories into books, a mode that helps to stay with one's work, profiles, forms in PDF files and a new tab with a landscape of its own. Elsewhere, many of these are programs of their own, and several rest on a trained model. This page is about what that did to the size of the browser, which rules kept it in check, and where we failed to keep it in check.

MB means 1,048,576 bytes here. All sizes are of the files that people download, or of the program inside them, measured on the files themselves.

## The numbers, release by release

| Version | Windows installer | Linux archive | Mac image (Apple silicon) | Program on Linux, unpacked |
| --- | --- | --- | --- | --- |
| preview.1 | 38.6 | 35.2 | 52.8 | 125.9 |
| preview.3 | 38.3 | 34.2 | 52.0 | 121.8 |
| preview.9, the first without C and C++ | 38.3 | 34.6 | 52.0 | 123.6 |
| preview.11 | 41.4 | 38.2 | 54.8 | 128.8 |
| preview.15 | 41.8 | 38.6 | 55.3 | 129.8 |
| preview.20 | 42.4 | 39.2 | 55.9 | 133.3 |
| preview.23 | 42.3 | 39.6 | 56.6 | 134.5 |
| preview.25 | 42.4 | 39.7 | 56.7 | 135.0 |
| preview.27 | 45.4 | 43.6 | 61.3 | 147.1 |
| preview.28 | 49.5 | 47.3 | 66.5 | 159.2 |
| preview.29 | 49.9 | 48.0 | 67.2 | 161.3 |
| preview.31 | 50.1 | 48.2 | 67.4 | 161.6 |
| preview.32 | 53.9 | 52.2 | 68.9 | 174.9 |
| preview.33 | 56.7 | 54.8 | 71.5 | 183.8 |
| 0.2 | 58.7 | 54.7 | 50.5 | 187.3 |

```mermaid
xychart-beta
    title "Linux archive, MB"
    x-axis [p1, p3, p9, p11, p15, p20, p23, p25, p27, p28, p29, p31, p32, p33, "0.2"]
    y-axis "MB" 30 --> 60
    line [35.2, 34.2, 34.6, 38.2, 38.6, 39.2, 39.6, 39.7, 43.6, 47.3, 48.0, 48.2, 52.2, 54.8, 54.7]
```

Four things can be read from this.

**Leaving C and C++ behind cost almost nothing in size.** The program of preview.9 is 2.3 MB smaller than that of preview.1. That doesn't show that Rust makes programs small. It shows that a large replacement doesn't have to make them large.

**A few releases made nearly all of the growth.** From preview.11 to preview.25, with hundreds of changes, the archive grew by 1.5 MB. Then preview.27 added about 4 MB and preview.28 nearly 4 more.

**The browser is growing.** The Linux archive of 0.2 is more than half as large again as that of preview.1, and its program is 49 % larger. We call Sanderling small because the download is about 50 MB and everything heavy stays outside. We can't call it "as small as on the first day".

**Packing counts as much as building.** The Mac image of 0.2 is 21 MB smaller than the one before, with more inside. We had packed it in the format that Apple's tool takes by itself, and now use LZMA, which macOS reads since 10.15. The Linux archive got its new packing in the same release, and so it didn't grow although the program did. Nobody had looked at either for 33 releases.

## What fills the program

The parts of the Linux program, from its own table of sections:

| Part | preview.1 | preview.15 | preview.31 | preview.32 | 0.2 |
| --- | --- | --- | --- | --- | --- |
| Machine code | 80.4 | 85.9 | 112.2 | 122.0 | 130.4 |
| Data that is only read: tables, texts, fonts, pictures | 23.2 | 22.6 | 23.7 | 25.1 | 27.2 |
| Tables for unwinding the stack | 11.0 | 10.5 | 13.3 | 14.2 | 15.3 |
| Addresses that are set at the start | 10.5 | 10.3 | 11.7 | 12.9 | 13.7 |

Nearly all the growth is machine code and what belongs to it. Up to preview.31, the data grew by half a megabyte, and up to 0.2 by 4 MB in all. That is the result of a rule: a feature may bring code and text, but not a pile of files.

Some of the code isn't there because of features. The compiler gets a record of what runs often, and it makes those paths longer to make them faster, see [Build and releases](Build-and-Releases.md). Both causes went into the same releases, and we haven't measured them apart. So we can't say how much of the growth is features and how much is speed.

The tables for unwinding look like waste, and we looked at them for that reason. They let a panic in one tab end as an error of that tab. We kept them.

## The rules that kept it in check

### 1. A model is downloaded when somebody uses it

The largest things aren't in the installer. The reading voice is 66 million bytes, the model of Focus Mode 34 million, the one that hears you 63 million, and those for avatars 500 million. Together they would have made the download more than ten times as large for everybody, including all who never use any of them.

So each is fetched once, after you have started the feature that needs it. [How that is done](Reading-and-Focus.md#models-that-are-fetched-when-they-are-used) takes about sixty lines. What happens when a download fails was designed first: Focus Mode goes on with its lists of sites, and the voice says that it couldn't be fetched.

### 2. A model gets only the arithmetic it needs

The usual way to run a trained model is to bring a runtime along, a library that can run any model. The common ones are large and written in C++, which [we don't compile](One-Hundred-Percent-Rust.md).

A single model needs very little of that. Focus Mode's model is a network of the kind BERT: twelve layers, 384 numbers for a text. Running it takes a product of matrices, a softmax, a layer norm and one curve. That is one file, [model.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/focus/src/model.rs), with about 450 lines. Its largest loop is written so that the compiler can do several sums at once on newer processors.

The voice is more complicated, and there we didn't write our own. We took the two Rust crates of its makers' ecosystem, copied them into the repository and cut away what we don't use: graphics card code, cloning of voices, and the parts that needed a C compiler. A test program with the whole voice part was 7 MB, so that is the most it can add.

### 3. Numbers are kept coarse

Models are published with 16 or 32 bits for each number. That precision matters while they learn. To run them, 8 bits are mostly enough, if each row of numbers has its own scale. Focus Mode's model is kept that way, in a quarter of its published size. [Fewer bits](Reading-and-Focus.md#fewer-bits) has the details and what went wrong.

### 4. A picture is a few kilobytes of text

The landscape of the new tab begins as a shader of 43,961 bytes, which works out every pixel, so it is sharp on every screen and there is no picture to ship. See [Scenes from text](Scenes-from-Text.md).

### 5. Use what the browser already is

A browser is a large library for showing things. Read Mode, the viewer for PDF files, the welcome page and the settings are web pages that our own engine shows. None of them brought a toolkit. The fields of a PDF form are ordinary HTML fields above the picture of the page, and so the keyboard, screen readers and agents can use them without one extra line.

### 6. What isn't used doesn't run

Size on disk is one cost, memory is the other. The voice has a process of its own, which ends 30 seconds after the last sentence, and with it all its memory. The thread with the dictionary lets go of it when nobody has typed for a while. A profile that isn't open is a folder and nothing else.

## What the new parts weigh

Not all of it is measured. This is:

| Part | In the download | Fetched when used |
| --- | --- | --- |
| Listen Mode | less than 7 MB of program | 66 million bytes |
| Read Mode | six font files, 285 KB, and about 2,200 lines | nothing |
| Welcome page | a 164 KB model and one font | nothing |
| The question on the new tab | a model of 1.1 MB | nothing |
| Spelling | an English dictionary of 190 KB | nothing |
| Profiles | about 700 lines | nothing |

## What we tried and dropped

- **Optimizing everything for size.** The script part of the engine alone, built that way, made the program 118 MB instead of 126. Pages full of calls to the DOM became 6 to 11 % slower. We didn't take it. What runs seldom is built for size, and that was free.
- **A model that guesses which functions to compile first.** It was to make pages start faster. Before training it, we gave the compiler perfect knowledge of the right order, which no model can beat. Even that gained nothing: in every form that we tried, pages were ready a little later and not sooner. So the model was never trained, and the browser doesn't carry it.

The last one is the cheapest kind of failure. Ask what a perfect answer would bring before you build something that guesses.

## What is left

- **Measure features and speed apart.** Build one version with and without the record of what runs often, and one without each large part. Then we could say what each costs.
- **A budget.** Nothing stops a change that adds 5 MB today. A check in the build that names the growth of each change would.
- **Updates in pieces.** An update fetches the whole installer again. Only the difference would be far less.
- **Code that is off.** WebGPU is in every download and off for users. It should earn its place or be left out until it does.
