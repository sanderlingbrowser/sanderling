# Build and releases

How the source becomes a signed file, and what we learned from publishing some twenty previews in five days. How to build it yourself is in [docs/building.md](https://github.com/sanderlingbrowser/sanderling/blob/main/docs/building.md).

## The profile for downloads

Releases use a Cargo profile named `preview` in [Cargo.toml](https://github.com/sanderlingbrowser/sanderling/blob/main/Cargo.toml):

- **Thin LTO and one code unit per crate.** More optimization across crates, for more build time.
- **`opt-level = 2` in general, 3 for nearly ninety crates that pages wait for** (scripts, styles, layout, drawing, images, encryption), **"s" for code that runs seldom.** Level 3 everywhere made the program larger and nothing faster. Level "s" for the DOM would save another 8 MB, and cost pages full of scripts 6 to 11 %.
- **No `panic = "abort"`**, though it would be smaller. A panic in a page ends the page and not the browser, and that needs unwinding.

The program has some 125 to 140 MB. What fills it, on Windows at an early point: two thirds code, 18 MB of tables for unwinding, 14 MB of language data for `Intl`. 

## A record of what runs often

Profile-guided optimization tells the compiler which functions and branches are used. Chrome and Firefox do it. A special build counts while it opens pages. The real build uses the counts to put hot code together, inline where it helps, and make the rest small.

It gave about 10 % on Speedometer and 11 % on forty recorded pages on Linux, more than any single optimization by hand. On Windows, a record made there gave 5.5 % on top, better in 12 of 12 rounds.

**The trap:** a record finds functions by their names. Rust's symbol names contain a hash, and Cargo computes it from compiler flags, among other things. The recording build has different flags from the final one, *so nothing fits*, and the compiler says nothing. We had a wonderful record that did nothing at all. So [wrapper.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/packaging/profile/wrapper.rs) stands between Cargo and rustc and sets that hash from package name and version, and `build.py` ends with an error if too few functions are found.

A record stays good for a long time. After a day with many merges, a fresh one gained only 1 to 5 %.

What isn't in the record gets treated as seldom used. Generators weren't, and got slower. What you record is a decision about what will be fast.

[packaging/profile/README.md](https://github.com/sanderlingbrowser/sanderling/blob/main/packaging/profile/README.md) has the steps.

## Only Rust

[rust_only.py](https://github.com/sanderlingbrowser/sanderling/blob/main/packaging/rust_only.py) looks at what Cargo has compiled and stops a release if a crate brought C or C++. Without such a check, "100% Rust" would be true until the next `cargo update`. [One Hundred Percent Rust](One-Hundred-Percent-Rust.md) has the list of what was replaced, and what is still not Rust.

## Each system

**Windows.** The C runtime is linked in, so there are no DLLs next to the program, and it starts on a fresh Windows 10. The packaging script stops if the program needs a DLL that Windows doesn't have. Installed for one user, without an administrator. Since preview.29 there is a version for ARM too. Files carry a signature that Microsoft trusts. New programs still get a warning from Windows until enough people have run them, and no signature helps with that.

**Linux.** Built on Ubuntu 22.04, since a program needs at least the glibc that it was built with, and 2.35 covers Debian 12, Fedora 36 and later. There are `.deb`, `.rpm`, AppImage and a plain archive, for x64 and since preview.29 for ARM. There is also a Flatpak, for x64, which gets each version a little later. FFmpeg isn't included because of patents.

**macOS.** macOS 12 or later, on Apple silicon and since preview.31 on Intel processors too. These are two downloads. One app for both would double every download and every update. Homebrew installs it too. The Mac version is newer than the one for Windows, and less tested. Reports from people who use it help a great deal.

### What a second processor brings up

Rust, Cranelift and Graviola all support ARM, and we had an ARM version all along, on the Mac. So we expected a matter of packaging. What came up instead were assumptions that nobody had written down:

- **How large is a page of memory?** 4 KiB on every PC. An ARM Linux has 4, 16 or 64, as its kernel was built, and one program has to run on all of them. The [allocator](https://github.com/sanderlingbrowser/sanderling/blob/main/memory/src/system.rs) now counts in 16 KiB, which suits a Raspberry Pi 5, and asks the system for the real size before it gives anything back.
- **Which list of system calls?** The sandbox on Linux names them one by one, and the two processors have different numbers and partly different calls.
- **Is this Windows?** Servo knew Windows on x64 only, and took Windows on ARM for Linux.
- **The wrong version runs, almost.** Windows on ARM translates programs for x64, so the earlier version started and its window looked right. Its pages stayed empty. From preview.29 on, the version for x64 takes the one for ARM with its next update if it finds itself on such a computer.

All of this was tested on GitHub's ARM machines, which have no graphics card.

### Test machines that allow too much

Intel Macs came last, when we already had versions for x64 and for macOS. One thing was still different, and GitHub's Intel Macs would not have told us: the way we got memory for machine code works there, and on most other Intel Macs the system ends a program that does it.

A signed program on a Mac may only run machine code from memory that was [asked for with that purpose](https://github.com/sanderlingbrowser/sanderling/blob/main/js/crates/j8cranelift/src/executable.rs) from the start. The crate that we get such memory from does this on Apple silicon only. GitHub's Intel Macs don't check, as System Integrity Protection is off there. So [the workflow](https://github.com/sanderlingbrowser/sanderling/blob/main/.github/workflows/mac.yml) now signs a copy of the app with a flag that turns the check on for it, and opens pages with that. It also runs one test without the permission and expects it to *fail*. Otherwise a check that isn't on would look like one that passes.

Those machines have no graphics card either, and wake a waiting thread up to a tenth of a second late. Each run had other tests that didn't finish in time. There, and only there, a failed test is [repeated alone](https://github.com/sanderlingbrowser/sanderling/blob/main/packaging/macos/again.sh), up to three times. What is broken fails each time, and after a crash nothing is repeated.

If the version for Intel runs translated on Apple silicon, its next update is the one for Apple silicon, as on Windows.

## Updates

The copy from the Windows setup program updates itself, and since preview.27 the Mac app and the AppImage do too ([updater/](https://github.com/sanderlingbrowser/sanderling/blob/main/updater/README.md)). Every four hours it asks for one small file, the same for everybody, with no information about who asks. This file is signed with a key that isn't on any server. It names a version, its size and its hash. Only then is the package fetched and compared, unpacked next to the running version, and used at the next start.

Some decisions in there:

- **The signature is checked before anything else is read.** The parser of the file never sees unsigned bytes.
- **It expires.** Otherwise someone who controls the network could show an old file forever and keep a hole open. After 30 days without news, the button says so.
- **A version that fails to start three times is given up**, and the one before comes back, unless that one is known to have a hole.
- **There is a second key** in a drawer. If the first is lost, an update signed with the second replaces it. If both are lost, nobody can be reached any more. That is the one mistake in this project that couldn't be repaired.

### A pin that outlives its version

Every version on Windows is in a folder of its own, and old ones are deleted. The taskbar doesn't know that. Who pinned the running browser sometimes pinned the program of that very version, and two updates later the pin led nowhere. Since preview.32, each window [tells the taskbar](https://github.com/sanderlingbrowser/sanderling/blob/main/updater/src/windows.rs) to start the launcher, and the browser repairs old pins when it starts. It looks small, but for the person in front of it the browser was gone.

### Replacing the program that runs

On Windows a small launcher stands before the browser and picks the version. A Mac app and an AppImage are *one thing*, and nothing stands before them, so the browser does that part when it starts ([whole.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/updater/src/whole.rs)).

The two differ in when they can be replaced. An AppImage can go right away: the old file exists until the program that uses it ends, even if its name now leads to another. A Mac app is a folder, from which the running browser starts processes for its pages. Those of another version wouldn't understand it. So the app is replaced when the browser ends, or at the next start if that didn't happen.

In both cases the new version first has to run once and say its version. If the system is too old for it, it stops there, and the old one stays. The version before is kept until the new one has run for ten seconds.

The zip and the other Linux packages don't update themselves.

## How a release happens

1. Pull requests go to a working branch. Linux tests run there, with pages in processes of their own and without.
2. Windows and macOS builds start for a candidate. They take over an hour.
3. All test programs run on all three systems. A browser is opened by script on real sites, and errors in their scripts are compared with the last version.
4. Packages, checksums, signatures. The notes are written, with the known limits.
5. A person says yes. Then it is published, and the update after that.

The public repository gets the source of each release as one commit. Work between releases isn't public step by step, so its history reads as a series of large commits. This isn't ideal for people who want to follow, and it is one of the reasons for this wiki.

### What went wrong

- **preview.19** had passed everything, and stopped a video player and froze a news site. We had only looked at first screens. Now there is a round over 40 sites with their errors.
- **preview.14** was the first that knew of proxies. No test machine had one, so nobody had noticed that nothing loaded behind them.
- **Mac title bars** couldn't be dragged until preview.22. Our scripts had moved windows by other means than a mouse.

What these have in common is that the tests did what we thought of, on machines like ours.

## Dependencies

`Cargo.lock` names about a thousand packages, not all of which end up in any one build. About forty are [changed copies](Working-on-the-Servo-Fork.md) in `engine/`, and two are in `vendor/`. `Cargo.lock` is part of the repository, and releases are built with `--locked`. The toolchain is fixed in `rust-toolchain.toml`.

## What is left

- **Builds that others can reproduce** bit for bit. The signatures change the files, and paths are in there.
- **A channel for finished versions** next to the one for previews.
- **Public tests**: running the tests for pull requests in the public repository.
- **Real computers.** We would like to hear from anyone with an ARM laptop, a Raspberry Pi 5 or an Intel Mac. GitHub has Intel Macs only until the fall of 2027.
- **The systems' own stores**, and a Flatpak for ARM.
