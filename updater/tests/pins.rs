//! Pins on the taskbar have to work after the version that they were made from is gone.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sanderling_updater::install::Installation;
use sanderling_updater::windows::{forget_restart, repair_shortcuts, set_restart};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPED,
};
use windows::core::w;

fn folder(name: &str) -> PathBuf {
    // Without the short names that GitHub's machines have in it, as Windows resolves them.
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR").replace('/', r"\")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn run(script: &str) -> String {
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn pin(path: &Path, target: &Path, arguments: &str) {
    run(&format!(
        "$link = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); \
         $link.TargetPath = '{}'; $link.Arguments = '{}'; $link.Save()",
        path.display(),
        target.display(),
        arguments
    ));
}

fn target(path: &Path) -> String {
    run(&format!(
        "$link = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); \
         \"$($link.TargetPath)|$($link.Arguments)\"",
        path.display()
    ))
}

#[test]
fn pins_lead_to_the_launcher() {
    let folder = folder("pins");
    let installation = Installation::new(folder.join("Sanderling"));
    let launcher = installation.launcher();
    let version = installation
        .root()
        .join("versions")
        .join("0.1.0-preview.28");
    fs::create_dir_all(&version).unwrap();
    fs::write(&launcher, "launcher").unwrap();
    // One whose version is there, one whose version is gone, and two of no concern.
    fs::write(version.join("sanderling.exe"), "browser").unwrap();
    let gone = installation
        .root()
        .join(r"versions\0.1.0-preview.2\sanderling.exe");
    let other = folder.join("other.exe");
    fs::write(&other, "other").unwrap();
    let pins = folder.join("TaskBar");
    fs::create_dir(&pins).unwrap();
    pin(
        &pins.join("old.lnk"),
        &version.join("sanderling.exe"),
        "--kept",
    );
    let restarted = r#"--reopen "C:\Some where\reopen-1.json" --kept"#;
    pin(&pins.join("gone.lnk"), &gone, restarted);
    pin(&pins.join("good.lnk"), &launcher, "--kept");
    pin(&pins.join("restarted.lnk"), &launcher, restarted);
    pin(&pins.join("other.lnk"), &other, restarted);
    fs::write(pins.join("damaged.lnk"), "nothing").unwrap();

    assert_eq!(repair_shortcuts(&installation, &pins), 3);
    let repaired = format!("{}|--kept", launcher.display()).to_lowercase();
    for name in ["old.lnk", "gone.lnk", "good.lnk", "restarted.lnk"] {
        assert_eq!(target(&pins.join(name)).to_lowercase(), repaired, "{name}");
    }
    let untouched = target(&pins.join("other.lnk")).to_lowercase();
    assert!(untouched.contains("other.exe|--reopen"), "{untouched}");
    assert_eq!(repair_shortcuts(&installation, &pins), 0);
}

#[test]
fn windows_say_what_starts_them_again() {
    let installation = Installation::new(PathBuf::from(r"C:\Some where\Sanderling"));
    // SAFETY: a window of Windows' own class, which this thread also closes.
    unsafe {
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("test"),
            WS_OVERLAPPED,
            0,
            0,
            10,
            10,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let number = window.0 as isize;
        let text = |key| {
            let properties: IPropertyStore = SHGetPropertyStoreForWindow(window).unwrap();
            properties.GetValue(key).unwrap().to_string()
        };
        set_restart(number, &installation).unwrap();
        let command = text(&PKEY_AppUserModel_RelaunchCommand);
        assert_eq!(command, r#""C:\Some where\Sanderling\sanderling.exe""#);
        assert_eq!(text(&PKEY_AppUserModel_ID), "Sanderling.Browser");
        forget_restart(number).unwrap();
        assert_eq!(text(&PKEY_AppUserModel_RelaunchCommand), "");
        DestroyWindow(window).unwrap();
    }
}
