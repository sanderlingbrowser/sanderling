# Taking part in Sanderling

Sanderling is an early preview made by a very small team. Answers can take a while, and not every idea will fit.

## Reporting a problem

The easiest way is "Report a problem…" in Sanderling's main menu, which is private. To discuss it in public, use the [issue forms](../../issues/new/choose). They ask for what is needed to find the cause:

- **A site that looks wrong or does not work:** the full address, what you see, and what another browser shows. Try once with ad blocking off for the site (click the shield), and say whether that helps.
- **A crash or freeze:** the last lines of `crashes.txt` in Sanderling's data folder: `%LOCALAPPDATA%\Sanderling` on Windows, `~/Library/Application Support/Sanderling` on a Mac, `~/.local/share/sanderling` on Linux. The file holds places in our code and the version, not addresses or contents of pages.
- **An extension:** its name and version, and what it does in Chrome.

Take private things out of pictures and text first: issues are public. Report security problems [privately](SECURITY.md) instead.

## Changing the code

1. For anything larger than a small fix, open an issue first, so that nobody works on the same thing twice.
2. [docs/building.md](docs/building.md) says how to build. The first build compiles all of Servo and takes long.
3. Add a test where it can be tested. `cargo test --release` runs them all; pages for the tests are in `tests/`.
4. For a change that is about speed or memory, give the numbers before and after, and how you measured them.
5. Keep a pull request to one subject.

A problem that also happens in [Servo's own browser](https://servo.org/download/) is best fixed in [Servo](https://github.com/servo/servo), so that everyone gets the fix. Say so in the issue, and link to it.

## Licenses

By contributing you agree that your work is published under the license of the files you change: MIT for Sanderling's own code, BSD 3-Clause for the JavaScript engine in `js/`, and the Mozilla Public License 2.0 for the Servo files in `engine/`.
