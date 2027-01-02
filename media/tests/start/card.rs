//! Runs tests in a process that has a graphics card, or so FFmpeg thinks: its `libva` is the one of
//! `examples/pretended_va.rs`, and its device `/dev/null`.

use std::env;
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

/// What the card does wrong, for tests in such a process. None in all others.
pub fn fault() -> Option<String> {
    env::var("PRETENDED_VA").ok()
}

/// Runs a test of this program again with such a card. It has to say that it saw it all, as there
/// could also be no test with this name.
pub fn run(test: &str, fault: &str) {
    let own = env::current_exe().unwrap();
    // How deep this program lies depends on the version of Cargo.
    let mut places = own.ancestors().map(|folder| folder.join("examples/libpretended_va.so"));
    let Some(library) = places.find(|library| library.exists()) else {
        // Cargo builds it with all tests, but not with `--lib` or `--test`.
        println!("Not tried: `examples/pretended_va.rs` has not been built");
        return;
    };
    let folder = env::temp_dir().join(format!("sanderling-card-{}-{fault}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    for name in ["libva.so.2", "libva-drm.so.2", "libva-x11.so.2"] {
        symlink(&library, folder.join(name)).unwrap();
    }
    let mut path = vec![folder.clone()];
    path.extend(env::split_paths(&env::var_os("LD_LIBRARY_PATH").unwrap_or_default()));
    let output = Command::new(&own)
        .args([test, "--exact", "--nocapture"])
        .env("LD_LIBRARY_PATH", env::join_paths(path).unwrap())
        .env("SANDERLING_RENDER_NODE", "/dev/null")
        .env("PRETENDED_VA", fault)
        .output()
        .unwrap();
    fs::remove_dir_all(&folder).unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && text.contains("saw it all"), "{fault}: {text}");
}
