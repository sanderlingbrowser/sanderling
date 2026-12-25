//! Pages can put files into the folder for downloads, where the setup program runs. A DLL there
//! must not be loaded in the place of the one that belongs to Windows.

#![cfg(windows)]

use std::process::Command;

/// Of those that such programs load, the ones that Windows does not always take from its own
/// folder, and some that are known from attacks on other setup programs.
const NAMES: &[&str] = &[
    "bcrypt",
    "bcryptprimitives",
    "comctl32",
    "cryptbase",
    "cryptsp",
    "dwmapi",
    "iertutil",
    "kernel.appcore",
    "ntmarta",
    "oleacc",
    "profapi",
    "propsys",
    "srvcli",
    "textshaping",
    "urlmon",
    "userenv",
    "uxtheme",
    "vcruntime140",
    "version",
    "wldp",
    "windows.storage",
];

#[test]
fn planted_libraries_are_not_loaded() {
    let folder = std::env::temp_dir().join(format!("sanderling-planted-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for name in NAMES {
        // Windows stops a program that tries to load one of these.
        std::fs::write(folder.join(format!("{name}.dll")), "not a library").unwrap();
    }
    for (name, program, code) in [
        // Each says that there is nothing to install or start.
        ("setup.exe", env!("CARGO_BIN_EXE_sanderling-setup"), 1),
        (
            "uninstall.exe",
            env!("CARGO_BIN_EXE_sanderling-uninstall"),
            0,
        ),
    ] {
        let copy = folder.join(name);
        std::fs::copy(program, &copy).unwrap();
        let status = Command::new(copy)
            .arg("/S")
            .current_dir(&folder)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(code), "{name} ended with {status}");
    }
    let _ = std::fs::remove_dir_all(&folder);
}
