//! Programs that drive the browser never get the profile that the user had last.

use std::process::Command;

/// Only the ways to start that open the last profile take the option for another one, see
/// `is_by_hand` in `src/main.rs`. So each refusal here also says that the last one stays closed.
#[test]
fn drivers_get_no_profile() {
    let data = std::env::temp_dir().join(format!("sanderling-driven-{}", std::process::id()));
    for mode in ["--mcp", "--webdriver=0", "--remote-debugging-port=0"] {
        let output = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .args(["--profile=main", mode])
            .env("XDG_DATA_HOME", &data)
            .env("LOCALAPPDATA", &data)
            .env("HOME", &data)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && said.contains("usage:"), "{mode}: {said}");
    }
    assert!(!data.exists());
}
