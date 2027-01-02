# One hundred percent Rust

No C or C++ code is compiled into Sanderling. This page says what that sentence covers, what each replaced part was and how we chose its successor, and whether it was worth it.

## What the claim means

It means that every source file compiled into the browser is Rust. A script checks this for all three systems on every release: [rust_only.py](https://github.com/sanderlingbrowser/sanderling/blob/main/packaging/rust_only.py) goes through the dependency tree, looks for packages that build C, C++ or assembly files or ship finished machine code, and fails if there is one that nobody has explained.

It doesn't mean any of the following, and we try to say so whenever we make the claim:

- **There is assembly.** Our cryptography library has proven assembly inside Rust files.
- **There is `unsafe` code**, a lot of it. A garbage collector, a JIT compiler, an allocator and bindings to three operating systems can't be written without it. A mistake in there is as bad as it would be in C++.
- **System libraries are used**: graphics drivers, the video decoders of Windows and macOS, the FFmpeg that a Linux system has installed, the C library. On Windows a small part of Microsoft's C runtime is linked in.
- **Not everything around it is Rust.** The AppImage starts with a small C program that isn't ours. Packaging scripts are Python. Shaders are GLSL. The settings page is HTML, of course.

## Why bother

There are two reasons that hold up, and one that doesn't.

The first is security, with limits. Most serious faults in browsers are memory errors, and most of a browser's code handles data that somebody else controls: images, fonts, archives, scripts, certificates. For that kind of code, safe Rust removes the whole class of faults rather than single ones. Decoders for WebP, fonts and Zstandard are where this pays best. For the JIT compiler it pays little.

The second is that one toolchain is simpler. `cargo build` produces the browser on three systems. No CMake, no Python scripts that configure Clang, no libclang for bindings, no question of which C++ runtime is linked. One developer with one set of tools can change everything from the settings page to the garbage collector, and link time optimization works across all of it.

The reason that doesn't hold up is speed or size. When the last C and C++ parts were replaced, page loading stayed the same, and those parts had only been about 6 of 132 MB.

## Part by part

| Was | Is now | How we know it does the same |
|---|---|---|
| SpiderMonkey | [Our engine](JavaScript-Front-End.md), grown from j8 | test262, Servo's own expectations, real sites |
| ANGLE's shader validator | [webgl/checker](https://github.com/sanderlingbrowser/sanderling/tree/main/webgl/checker) | 3.6 million built-in calls and 1.7 million mutated shaders compared with ANGLE |
| SQLite | [redb](https://github.com/cberner/redb), behind [store](https://github.com/sanderlingbrowser/sanderling/tree/main/store/src) | Old profiles are carried over by a reader of our own |
| mimalloc | [memory](https://github.com/sanderlingbrowser/sanderling/tree/main/memory/src) | Tests that check every byte, and Speedometer |
| OpenType Sanitizer | [engine/fontsan](https://github.com/sanderlingbrowser/sanderling/tree/main/engine/fontsan) | About 2,900 fonts and 350,000 damaged copies: same verdict, same bytes |
| FreeType | [engine/font-glyphs](https://github.com/sanderlingbrowser/sanderling/tree/main/engine/font-glyphs), on skrifa | Same widths, pixels differ by at most 16 of 255 |
| Fontconfig | [installed-fonts](https://github.com/sanderlingbrowser/sanderling/tree/main/installed-fonts/src) | 1,170 of 1,170 font choices the same |
| aws-lc | [crypto](https://github.com/sanderlingbrowser/sanderling/tree/main/crypto/src): Graviola, or RustCrypto on older processors | Wycheproof's test vectors, comparison with OpenSSL |
| zstd | mzstd | 279 recorded files, byte for byte |
| glslopt, in the build | [trim.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/webrender/trim.rs) | Same pixels |
| GStreamer | [media](https://github.com/sanderlingbrowser/sanderling/tree/main/media/src) and the system's decoders | See [media](Media.md) |

The column on the right is the interesting one. In nearly every case the method was the same: build a program that contains both the old and the new part, feed both the same input, including millions of damaged ones, and compare. The old part is the best specification there is. It includes the parts nobody wrote down.

Three of these deserve more than a line.

### SQLite

The candidates were Turso, a rewrite of SQLite in Rust, and the key-value stores redb, fjall and sled. Turso was the natural choice and was in beta, with dozens of dependencies and without some features that we used. Looking closer, we didn't need SQL at all. History, the page cache, `localStorage` and IndexedDB are all keyed records. redb is small, pure Rust, has real transactions and survives crashes by design.

Removing SQLite didn't remove its files. People's older profiles were full of them, and importing from Chrome means reading SQLite too. So there is a small reader for the file format ([sqlite.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/store/src/sqlite.rs)), read-only, which also copes with a database that wasn't closed properly. It has 512 pages of cache and no query language. Old files stay for 14 days after they have been carried over. If someone goes back to an older version in that time and uses it, its changes are picked up again later.

redb brought two surprises. Only one process can have a file open, while a private window is a separate process that may want to suggest from history. So history is opened per operation, behind a lock file. And a file grows by doubling, so closing used to compact it, which on Windows waits for the disk ten times or more and made closing the browser about a second slower. Now only files that have grown by 64 MB are compacted.

### The allocator

A general allocator is a strange thing to write yourself, with excellent ones available. Ours exists for the garbage collector. When it [reads the native stack](Garbage-Collection-and-Heap.md#reading-the-native-stack), it has to ask for every word whether it is an address in one of our memory blocks, and where that block begins. mimalloc could answer, through internals that we would have had to depend on, and it is C.

So [memory](https://github.com/sanderlingbrowser/sanderling/blob/main/memory/src/lib.rs) follows mimalloc's design, with free lists for each page and for each thread, and changes three things. All memory lies in one stretch of addresses, so "is it ours" is one comparison. What is known about a page is kept in a table far away from it, where an overflowing buffer can't reach it. And the links between free blocks are mixed with a secret and checked when followed, so that writing to freed memory stops the program and doesn't hand out an address of an attacker's choice.

Size classes go in steps of 8 bytes up to 64, then eight steps per doubling, so at most an eighth is wasted. Freed memory goes back to the system quickly, because people judge browsers by what the task manager shows. How quickly is a trade that is worth 7 % of Speedometer, told in [the page on garbage collection](Garbage-Collection-and-Heap.md#freed-memory).

### Encryption

This is the one decision where we chose *not* to be purest. The options were RustCrypto for everything, which is Rust nearly throughout and took two to three times as much processor time in our comparison, or keeping aws-lc, which is C and assembly, or Graviola. [Graviola](https://github.com/ctz/graviola) is written by an author of rustls and takes its inner loops from s2n-bignum, where every routine comes with a machine-checked proof that it computes the right thing. Proven assembly seemed better than unproven Rust.

Graviola needs AVX2 and ADX, which nearly all x86 processors since about 2015 have, and stops if they are missing. So on older ones we use RustCrypto. Neither combination has been audited as a whole, and we say so.

Writing the glue taught us to distrust ourselves. The comparison program found that our wrapper padded the hash for one kind of P-256 signature wrongly, which would have refused every certificate of that kind. No site we visited had one. Another small thing cost a round trip on every first visit to many servers: the order in which key exchanges are offered. X25519 has to come second after the post-quantum one, or servers without that ask again.

## Fonts on Linux

Replacing Fontconfig sounds like the least interesting item in the list and was the most intricate. Fontconfig isn't a library that lists fonts. It is a small rule language, in XML, in which distributions express that Arial means Liberation Sans, that Japanese text prefers this family over that, and which fonts to pretend not to see. Users see at once if their browser chooses other fonts than everything else on their desktop.

So [installed-fonts](https://github.com/sanderlingbrowser/sanderling/blob/main/installed-fonts/src/lib.rs) reads the same configuration, implements the rules, and scores fonts in the same order of priorities. Its tests run `fc-match` and `fc-list` on the machine they are on and compare. Left out are Type 1 and bitmap fonts, which nothing in the browser can draw.

## Size

People asked why the program is so large. The last thorough look, on the Windows build of late December, gave 139.5 MB: 91 of code, 18 of tables for unwinding, 14 of language data for `Intl`, 16 of other data.

- Unwinding tables could go with `panic = "abort"`, but a panic in one page's code has to end that page and not the browser, so they stay.
- Optimizing everything for size would save the most. With `opt-level = "s"` for the script crate alone, the program was 118 MB, and pages full of DOM calls were 6 to 11 % slower. We didn't take that.
- What we took is a mix: level 2 by default, level 3 for the crates that pages wait for, and "s" for code that seldom runs. That gave 126.4 MB instead of 132.1 on Linux at the same speed. The list is in [Cargo.toml](https://github.com/sanderlingbrowser/sanderling/blob/main/Cargo.toml).

## Calls

[Calls](Media.md#calls) came last, with preview.28, and were a test of whether the rule holds for new things too. WebRTC usually means a large C++ library, OpenSSL or BoringSSL, libvpx and libopus. Here it is [str0m](https://github.com/algesten/str0m) for the connection, RustCrypto for its keys, and crates in Rust for VP8 and Opus. Our copy of str0m leaves out its own connections to cryptography, since [most of them bring C](https://github.com/sanderlingbrowser/sanderling/blob/main/vendor/str0m/Cargo.toml).

## What is left

- **Linux video.** H.264, VP9 and AV1 are decoded by an installed FFmpeg. Rust decoders exist for some of these, none of which we have tested, and H.264 and AAC come with patents, so shipping a decoder isn't only a technical question.
- **Windows' fonts** are found by DirectWrite, a system library. Since preview.27 we read the files [ourselves](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-fonts/platform/windows/design.rs), for speed: in the sandbox DirectWrite needs up to 0.4 seconds to open one, again in each process. [A tool](https://github.com/sanderlingbrowser/sanderling/blob/main/tools/fonts/src/main.rs) compares our numbers with its for all fonts of a computer.
- **`unsafe` in the crates we took over** has never been counted or reviewed as a whole.
