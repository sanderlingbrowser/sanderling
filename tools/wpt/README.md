# Web platform tests

`sanderling-wpt` opens the [web platform tests](https://github.com/web-platform-tests/wpt) with Sanderling's engine: the preferences of the browser (`src/engine.rs`), a window of 800 × 600 pixels that only exists in memory, and [WebDriver](https://www.w3.org/TR/webdriver2/) for tests that need a mouse or a keyboard. The tests' own runner starts it, through the small Python package in `product`.

This program is only for tests. The browser's own WebDriver is `sanderling --webdriver` (`src/driver`), which gives each session an empty profile and the browser's rules for addresses and files.

## Once

```sh
git clone --depth 1 https://github.com/web-platform-tests/wpt && cd wpt
python3 -m venv ../venv && . ../venv/bin/activate
pip install -r tools/wptrunner/requirements.txt -r tools/requirements_tests.txt
pip install SANDERLING/tools/wpt/product
./wpt make-hosts-file | sudo tee -a /etc/hosts
./wpt manifest
```

Linux needs `libegl1`, `libgl1-mesa-dri` and `mesa-vulkan-drivers`.

## Each time

```sh
cargo build --release -p sanderling-wpt
. venv/bin/activate
PROCESSES=4 tools/wpt/run.sh WPT-FOLDER RESULT-FOLDER --test-types testharness -- css/cssom-view dom
```

`RESULT-FOLDER` gets `report.json`, in the format of [wpt.fyi](https://wpt.fyi), and `raw.log` with one line per event. `SANDERLING_WPT` names another program, to compare two versions. `--binary-arg=--pref --binary-arg=NAME` before `--` switches on a preference that the browser still has off, such as `dom_serviceworker_enabled`.

`SANDERLING_WPT_NOTIFICATIONS=1` allows notifications, for the folder `notifications` alone. Tests that first want to be asked cannot run then.

## Reading the results

- Say how many of the checks inside of the tests pass, and which folders were run. A test whose page stops has fewer checks than it should, so also look at timeouts and errors.
- A few folders have most of the checks: `encoding` alone has more than a million. Never add them up with the others.
- Many tests are for things that no browser has yet. Their names contain `tentative`.
- With a busy machine, more tests take too long. Compare two versions one after the other, not beside something else.
