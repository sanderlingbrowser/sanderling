# A record of what runs often

The compiler makes the code that runs often fast, and the rest small, when it knows which is which. `often.profdata.xz`
says so: it was recorded while the browser opened pages (profile-guided optimization, as in Chrome and Firefox). It holds
only counters of our own code, nothing of the pages.

The x64 MSVC build on Windows uses `windows.profdata.xz`, which combines the shared record with one from Windows.
Native x64 GNU/Linux builds use `linux.profdata.xz`. Other builds use the shared record.
`wrapper.rs` gives each crate the same names everywhere. What is only on one system, or has changed since
the record was made, is built as without a record. So it
need not be made anew for each version, but now and then.

The browser builds without all this too, with plain `cargo build --profile preview --bin sanderling`. It does the same
then, and is about a tenth slower.

## Using it

    python3 packaging/profile/build.py --profile preview --locked --bin sanderling

It takes the arguments of `cargo build`, and ends with an error if the names in the record are not those of the build.

## Making it

With the profile of the downloads:

    PROFILE_RECORD=/tmp/record python3 packaging/profile/build.py \
        --profile preview --locked --target x86_64-unknown-linux-gnu --bin sanderling

`--target` keeps what only runs during the build out of it. Open pages in that program with the sandbox off
(`"sandbox": false` in settings.json) and SANDERLING_PROCESSES=0, or page processes can't write, and close the window:
the record is written when the program ends. Then:

    llvm-profdata merge --sparse -o often.profdata /tmp/record/*.profraw
    xz -k often.profdata

`--sparse` leaves out what never ran. The recording program takes about twice as long for a page. Look into the file
before it is published: it should hold names of functions only (`strings often.profdata`).

`llvm-profdata` is in the component `llvm-tools` of the toolchain, below `lib/rustlib/*/bin`.

## Refreshing the Windows record

Use the same compiler and source for recording and building. On x64 Windows, use the target
`x86_64-pc-windows-msvc` in the recording command above. The [recording job](https://github.com/sanderlingbrowser/sanderling/actions/runs/52608545960)
used a local grid, an article and a mailbox with filtering, sorting and canvas drawing.
The [page driver](https://github.com/sanderlingbrowser/sanderling/blob/fd80e631b95f89f43be0df0dffa6de97cc371b8b/tools/record_profile.py)
checks the page results. Training excluded Speedometer, pricing and report aggregation.
The repository's article and grid benchmarks reuse content from these training pages.

Merge the browser's raw files into `windows-only.profdata` using `llvm-profdata merge --sparse`.
With `llvm-profdata` on the path, run these commands from `packaging/profile` in a clean working tree.

    python -c "import lzma, pathlib as p; p.Path('shared.profdata').write_bytes(lzma.decompress(p.Path('often.profdata.xz').read_bytes()))"
    llvm-profdata merge --sparse -o combined.profdata shared.profdata windows-only.profdata
    llvm-profdata show combined.profdata
    python -c "import lzma, pathlib as p; p.Path('windows.profdata.xz').write_bytes(lzma.compress(p.Path('combined.profdata').read_bytes()))"

Each input receives weight one. Refresh the Windows archive when the shared one changes.
Build as usual and look for `Using windows.profdata.xz`. The compressed record is a build input.
The browser does not need these archives at runtime.

## Refreshing the Linux record

The [recording job](https://github.com/sanderlingbrowser/sanderling/actions/runs/52969167892) used
`x86_64-unknown-linux-gnu` on [45c4b10](https://github.com/sanderlingbrowser/sanderling/tree/45c4b10be6f8ce4ddcad5684e91c78c9f7a8ad81).
The [driver](https://github.com/sanderlingbrowser/sanderling/blob/ea1d4bd45d43ca9ca4e999a83fff40384b1c48fe/tools/record_profile.py)
opened a local article, mailbox and grid, then checked rail connections and journal searches in a separate run.
Training excluded Speedometer, pricing and report aggregation.

The [merge step](https://github.com/sanderlingbrowser/sanderling/blob/ea1d4bd45d43ca9ca4e999a83fff40384b1c48fe/.github/workflows/linux-native-training.yml#L74-L88)
combines the shared record and both runs with weight one each. Copy `evidence/blended.profdata.xz` from the
`linux-native-training` artifact to `packaging/profile/linux.profdata.xz`. Build as usual and look for
`Using linux.profdata.xz`. Without an explicit `--target`, the selector asks the pinned nightly Cargo
for its configured target. Cross builds, multiple targets and failed lookups use the shared record.
