# Building and measuring

## Building on Windows

You need:

- [rustup](https://rustup.rs/), which installs the right Rust version by itself
- Visual Studio Build Tools with the C++ x64 tools, C++ ATL and a Windows SDK (10.0.19041 or later)
- LLVM (for `libclang`) and CMake

Sanderling, Servo and our JavaScript engine are Rust. These tools are for the C and C++ libraries that remain, such as ANGLE's shader compiler and SQLite.

```
cargo run --release -- https://servo.org
```

The first build compiles all of Servo and is slow. Later ones are quick.

## Building on Linux

On Ubuntu or Debian:

```
sudo apt install build-essential clang libclang-dev lld llvm cmake pkg-config python3 m4 nasm libfontconfig-dev libfreetype-dev libegl1-mesa-dev libgl1-mesa-dev libx11-dev libxkbcommon-x11-dev libwayland-dev
cargo run --release -- https://servo.org
```

`packaging/linux/package.py` makes a `.deb`, an `.rpm` and a plain archive, and says how. The program needs at least the glibc of the system it was built on, so packages for others are built on Ubuntu 22.04.

Sanderling runs on Wayland and X11. When it is started again, the window that is open gets a new tab. Two things differ from Windows: cookies are not encrypted on disk, and extensions also load from the folder `extensions` in the data folder, `~/.local/share/sanderling`.

## Building on macOS

You need a Mac with Apple silicon, macOS 12 or later, Xcode's command line tools, CMake and rustup. `packaging/macos/package.py` makes the app; `.github/workflows/mac.yml` has the exact steps.

## Measuring

```
cargo build --release
cargo run --release --bin bench
```

This loads each page in `pages/` five times, every time in a new copy of the browser, and prints the middle result. Give it addresses to measure real sites, and `--runs N` to change the number of runs. Private memory is the number to compare; "in RAM" also counts memory shared with other programs. Memory is read two seconds after the page has loaded. The windows stay hidden while measuring.

To look at a page without disturbing your work, `sanderling --left-monitor URL` opens it on the leftmost monitor without taking focus. It refuses to run if that is the main monitor.

`cargo test --release` loads the same pages and fails if one breaks or goes past the limits in `tests/page_load.rs`.

### Comparing with Brave

```
cargo build --release
target\release\compare.exe [--runs N] PATH-TO-OTHER-BROWSER
```

This loads the same pages in Sanderling and in a browser based on Chromium, taking turns. Both are timed by the server the pages come from: "open" is from starting the browser to the page having loaded, "load" is from the page being requested. Private memory is added up over all processes of the browser. The other browser gets a new, temporary profile, and copies of it that are already running are left alone.

It opens many windows, so it refuses to run on the normal desktop. Start it on a separate one, made with `CreateDesktop`.

For numbers to compare with other browsers, build with `--profile dist`, which takes much longer to compile.
