# Working on the Servo fork

`engine/` holds about forty changed crates: some twenty-five of Servo 0.9.0, plus Stylo, WebRender, taffy, resvg, tiny-skia and a few small ones. [engine/README.md](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/README.md) lists what was changed in each crate, and it is the most detailed document in the repository. This page is about how the fork works and how to change it without making the next merge harder.

## Patches at the level of crates

Servo is published on crates.io as about eighty crates. We don't carry a fork of its repository. `[patch.crates-io]` in [Cargo.toml](https://github.com/sanderlingbrowser/sanderling/blob/main/Cargo.toml) replaces single crates with the copies in `engine/`, and all others come from crates.io untouched.

This has good consequences. A crate that we don't touch costs nothing, and the list of patched crates says at a glance where we differ. It has one bad one: changing a trait in a small shared crate means carrying that crate too, and then everything has to agree on the changed version. That is why some crates in `engine/` have only a few lines of change.

Many comments on changes start with "Sanderling:" or "Added for Sanderling", and there are about three thousand of them. `grep` finds these, but not every change has one. To see all of them, compare with what was published, as the next section shows. The public repository gets one commit for each preview, so its history says which version a change came with, and not more.

## See what we changed in a crate

The published crates are the other half of this fork's documentation. Each folder in `engine/` keeps the version number of the crate that it came from in its `Cargo.toml`, so the original is one download away:

```sh
mkdir -p /tmp/original
curl -sSL https://static.crates.io/crates/servo-paint/servo-paint-0.9.0.crate | tar -xz -C /tmp/original
diff -ru /tmp/original/servo-paint-0.9.0 engine/servo-paint | less
```

We did this for all of them with preview.29, leaving out `fontsan`, which is written anew behind the old interface. In files that were there before, about 82,000 lines are added and 26,000 removed, in about 11,400 places in 795 files. Another 74,000 lines are in 356 files of our own. Comments and tests count in these numbers, and so do interface definitions.

The places aren't spread evenly. Twenty Rust files have more than a quarter of them, and these are where a merge will hurt:

| File | Changed places | Why so many |
|---|---|---|
| [webgl_thread.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-webgl/webgl_thread.rs) | 292 | It draws with our own WebGL in place of OpenGL. Twice as many lines went as came. |
| [constellation.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/constellation.rs) | 255 | Sites in processes of their own, navigation, history, pages that rest |
| [document.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/document/document.rs) | 186 | Nearly every feature of a page passes through its document |
| [layout_impl.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/layout_impl.rs) | 183 | When layout runs, and how much of it can be left out |
| [webglrenderingcontext.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-script/dom/webgl/webglrenderingcontext.rs) | 182 | The page's side of WebGL |
| [display_list/mod.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-layout/display_list/mod.rs) | 168 | What is painted, and in which order |

At the other end, 230 of the 673 changed Rust files have three places or fewer.

## A map of Servo's threads

```mermaid
flowchart TB
  subgraph browser["Browser process"]
    ui["Window, tabs, extensions<br>src/"]
    const["Constellation<br>who shows what, navigation, history"]
    net["Network threads<br>servo-net"]
    paint["Painter, WebRender<br>servo-paint"]
    gl["WebGL thread<br>servo-webgl"]
    gate["Gateway<br>checks what pages ask"]
  end
  subgraph page["Page process, one per site"]
    script["Script thread<br>DOM, JavaScript, event loop"]
    layout["Layout<br>runs on the script thread and helpers"]
    workers["Workers"]
  end
  script <--> gate
  gate <--> const
  gate <--> net
  layout -- "display lists" --> gate
  gate --> paint
  script -- "WebGL commands" --> gate
  gate --> gl
  gl --> paint
  ui <--> const
  ui <--> paint
```

- **The constellation** knows all tabs, frames and their histories, and decides which process a page goes to. It never blocks on a page.
- **The script thread** has a page's DOM and runs its scripts. All same-site pages in one process share it.
- **Layout** reads the DOM while the script thread waits, builds boxes and fragments in parallel, and sends a display list to the painter.
- **The painter** scrolls, animates and composites without asking the page.

If you come from Chromium: the constellation is roughly the browser process's frame tree and navigation code, the painter is viz and cc in one, and the gateway is ours, see [processes](Processes-and-Sandbox.md).

## Where our changes are

| Area | Crates | Pages here |
|---|---|---|
| Isolated worlds, content scripts | `servo-script-bindings`, `servo-script` | [Hosting](Hosting-the-Engine-in-Servo.md), [Extensions](Extensions.md) |
| Request rules, cookies, cache, proxies | `servo-net`, `servo-net-traits` | [Networking](Networking-Cookies-and-Storage.md) |
| Early fetching | `servo-net`, `servo-script` | [Page loading](Page-Loading.md) |
| Showing pages in one piece, animations | `servo-paint`, `servo-layout` | [Painting](Painting-and-Frame-Pacing.md) |
| Processes | `servo-constellation`, `ipc-channel` | [Processes](Processes-and-Sandbox.md) |
| CSS features | `stylo`, `servo-layout`, `taffy` | [Compatibility](Web-Compatibility.md) |
| Drawing shapes and text | `webrender`, `resvg`, `tiny-skia`, `servo-canvas`, `servo-fonts` | [Painting](Painting-and-Frame-Pacing.md) |
| WebGL | `servo-webgl`, `servo-canvas-traits` | [WebGL](WebGL-on-wgpu.md) |

## Habits that keep a merge possible

- **New files rather than long insertions.** Most of our larger additions are files of their own with one call from the original code: `link_guesses.rs`, `fades.rs`, `gateway.rs`, `isolated_world.rs`. A merge conflict in one line is easy.
- **No reformatting.** Plain `cargo fmt` changes about a hundred files in this tree and buries the real change. Format only the files you touched, with `rustfmt --edition 2024 --config skip_children=true FILE`.
- **Explain at the change.** The comment should say what a page did that made it necessary. Upstream may have solved the same thing in another way, and whoever merges has to know what to test.
- **Update the table in engine/README.md** in the same commit.

## Traps

- **A feature can be switched off in three places.** The browser's preferences, Servo's own preferences, which overwrite some of Stylo's, and `cfg!(feature = "gecko")` in Stylo's property parsers. A CSS property that parses in a unit test may be off in the program. Always try it in the real one.
- **New messages between a page and the browser** must be allowed in [gateway.rs](https://github.com/sanderlingbrowser/sanderling/blob/main/engine/servo-constellation/gateway.rs). Without that they work in a build with the sandbox off and are lost with it on. Run the tests both ways.
- **`cargo test --workspace` leaves out the engine crates' own tests**, since they aren't workspace members. To run them, add the crate to `members` for a moment.
- **Two worktrees with one target folder** overwrite each other's builds.
- **Compiling `servo-script` takes 4 to 5 GB of memory.** Two at once can end a build on a machine with 16.
- **Attributes that Servo keeps as atoms**, such as `name`, must be set with the function for atoms from Rust code too.

## Moving to a newer Servo

This has not been done yet. The plan is to copy the new crates over the old ones in one commit, so that the difference between that commit and the previous import is exactly what Servo changed, and then to apply our changes again, crate by crate. For a single file that is a merge of three versions: ours, the published one that ours came from, and the new one. `git merge-file ours.rs published.rs new.rs` does it and marks what it can't decide.

### A rehearsal

On 1 January 2027, 0.9.0 is still the newest Servo on crates.io, but four of the crates around it have newer versions, not counting two small ones that belong to Stylo. So we merged their files by machine, only to count. Nothing of the result was compiled or is in the browser.

| Crate | Files we changed | Files they changed | Files changed by both | Conflicts |
|---|---|---|---|---|
| `stylo` 0.25.0 to 0.26.0 | 57 | 85 | 30 | 12, in 10 files |
| `taffy` 0.16.1 to 0.17.0 | 7 | 20 | 7 | 3, in 2 files |
| `resvg` 0.50.0 to 0.51.0 | 4 | 20 | 3 | 1 |
| `selectors` 0.43.0 to 0.44.0 | 4 | 1 | 1 | none |

Sixteen conflicts can be read one by one. They are also the easy part. A merge by machine sees only lines that touch. It doesn't see that a function now expects its caller to have done something, or that upstream has added the same feature in another file, so that there are now two.

For Servo's own crates we can only look back. Version 0.9.0 came out 33 days after 0.8.0, and of the 2,006 source files in the crates that we carry, 507 differ between the two. We have changed 684 of the 2,006 since. Both lists have 336 files in common, which is half of ours. If the next version is like the last, every second file that we touched will have been touched by Servo too. That isn't bad luck: both of us work where browsers are unfinished.

What we take from this is an order of work. The small crates with few changes go first, as they can be compiled and tested alone. Then come Stylo and the crates that only define messages, because everything else has to agree with them. `servo-script` and `servo-layout` come last and take the most time. The tests that matter most are not the merged crates' own, but ours in [tests](https://github.com/sanderlingbrowser/sanderling/tree/main/tests), since they describe what pages need and not how the engine does it.

### Why it can't wait for ever

It is one of the larger pieces of [work ahead](Roadmap.md), and it gets larger with every week. Servo is moving quickly, in particular in layout and in the standards that we also added ourselves. For each of our own additions, the first question in the merge should be whether upstream has it now. Where it does, theirs should win unless ours is measurably better, as each patch that we drop is one that we needn't carry.
