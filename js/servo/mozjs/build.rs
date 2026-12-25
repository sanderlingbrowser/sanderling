/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Turns SpiderMonkey's bindgen output (`bindings/`) into Rust functions that call `src/engine`
//! (see `stub_bindings.py`).

use std::path::PathBuf;
use std::process::Command;

fn main() {
    // On Windows it often has the second name only, and the first can be a hint to the store.
    let python = ["python3", "python"]
        .into_iter()
        .find(|name| {
            let version = Command::new(name).arg("--version").output();
            version.is_ok_and(|output| output.status.success())
        })
        .expect("Python 3 is needed");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    for name in ["jsapi.rs", "gluebindings.rs"] {
        let status = Command::new(python)
            .args(["-I", "stub_bindings.py"])
            .arg(format!("bindings/{name}"))
            .arg(out.join(name))
            .arg("src/engine")
            .status()
            .expect("failed to run Python");
        assert!(status.success(), "stub_bindings.py failed for {name}");
    }
    println!("cargo:rerun-if-changed=stub_bindings.py");
    println!("cargo:rerun-if-changed=bindings");
    println!("cargo:rerun-if-changed=src/engine");
}
