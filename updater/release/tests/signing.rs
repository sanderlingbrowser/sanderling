//! Signs an announcement the way the person who releases does it, with
//! `packaging/sign-update.cmd.template` and a password that Windows keeps encrypted.

#![cfg(windows)]

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use sanderling_release::make_key;
use sanderling_updater::PublicKey;
use sanderling_updater::announcement::{Source, sha256};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData};

const PACKAGE: &[u8] = b"a package";
const ARM_PACKAGE: &[u8] = b"a package for Windows on ARM";
const MAC_PACKAGE: &[u8] = b"a package for macOS";
const INTEL_MAC_PACKAGE: &[u8] = b"a package for macOS on Intel";
const APPIMAGE: &[u8] = b"an AppImage";
const ARM_APPIMAGE: &[u8] = b"an AppImage for ARM";

#[test]
fn signs_with_a_double_click() {
    let folder = std::env::temp_dir().join(format!("sanderling signing {}", std::process::id()));
    let work = folder.join("signed-1.2.3");
    fs::create_dir_all(&work).unwrap();
    let key = folder.join("update.key");
    let public = make_key(&key, Some("a password".into())).unwrap();
    fs::write(folder.join("update.password"), protect(b"a password")).unwrap();
    let program = env!("CARGO_BIN_EXE_sanderling-release");
    fs::copy(program, folder.join("sanderling-release.exe")).unwrap();
    // In the place of what would be fetched from the release.
    for (name, content) in [
        ("sanderling-1.2.3-windows-x64.tar.zst", PACKAGE),
        ("sanderling-1.2.3-windows-arm64.tar.zst", ARM_PACKAGE),
        ("sanderling-1.2.3-macos-arm64.tar.zst", MAC_PACKAGE),
        ("sanderling-1.2.3-macos-x64.tar.zst", INTEL_MAC_PACKAGE),
        ("sanderling-1.2.3-x86_64.AppImage", APPIMAGE),
        ("sanderling-1.2.3-aarch64.AppImage", ARM_APPIMAGE),
    ] {
        fs::write(work.join(name), content).unwrap();
    }
    let hashes = [
        PACKAGE,
        ARM_PACKAGE,
        MAC_PACKAGE,
        INTEL_MAC_PACKAGE,
        APPIMAGE,
        ARM_APPIMAGE,
    ]
    .map(sha256);

    for index in 0..6 {
        let mut wrong = hashes.clone();
        wrong[index] = sha256(b"another");
        let output = sign(&folder, &wrong);
        assert!(output.contains("STOPPED"), "{output}");
        assert!(!work.join("preview.txt").exists());
    }

    let read = |public: &str| {
        let source = Source {
            address: String::new(),
            keys: vec![PublicKey::from_base64(public).unwrap()],
        };
        source
            .read(&fs::read(work.join("preview.txt")).unwrap())
            .unwrap()
    };
    // Without those for macOS.
    let [windows, windows_arm, _, _, linux, linux_arm] = hashes.clone();
    let output = sign(
        &folder,
        &[
            windows,
            windows_arm,
            String::new(),
            String::new(),
            linux,
            linux_arm,
        ],
    );
    assert!(output.contains("DONE"), "{output}");
    let systems: Vec<_> = read(&public).packages.into_keys().collect();
    assert_eq!(
        systems,
        [
            "linux-arm64-appimage",
            "linux-x64-appimage",
            "windows-arm64",
            "windows-x64"
        ]
    );

    let output = sign(&folder, &hashes);
    assert!(output.contains("DONE"), "{output}");
    assert!(!output.contains("a password"));
    let news = read(&public);
    assert_eq!(news.version.to_string(), "1.2.3");
    assert!(news.packages["windows-x64"].is(PACKAGE));
    assert!(news.packages["windows-arm64"].is(ARM_PACKAGE));
    assert!(news.packages["macos-arm64"].is(MAC_PACKAGE));
    assert!(news.packages["macos-x64"].is(INTEL_MAC_PACKAGE));
    assert!(news.packages["linux-x64-appimage"].is(APPIMAGE));
    assert!(news.packages["linux-arm64-appimage"].is(ARM_APPIMAGE));
    let _ = fs::remove_dir_all(&folder);
}

/// Runs the script without its download. Returns what it says.
fn sign(folder: &Path, [windows, arm, macos, intel_mac, linux, linux_arm]: &[String; 6]) -> String {
    let script = include_str!("../../../packaging/sign-update.cmd.template");
    let filled: Vec<String> = script
        .lines()
        .filter(|line| !line.contains("curl.exe"))
        .map(|line| {
            if line.starts_with("set VERSION=") {
                "set VERSION=1.2.3".into()
            } else if line.starts_with("set WINDOWS=") {
                format!("set WINDOWS={windows}")
            } else if line.starts_with("set WINDOWS_ARM64=") {
                format!("set WINDOWS_ARM64={arm}")
            } else if line.starts_with("set MACOS=") {
                format!("set MACOS={macos}")
            } else if line.starts_with("set MACOS_X64=") {
                format!("set MACOS_X64={intel_mac}")
            } else if line.starts_with("set LINUX=") {
                format!("set LINUX={linux}")
            } else if line.starts_with("set LINUX_ARM64=") {
                format!("set LINUX_ARM64={linux_arm}")
            } else {
                line.into()
            }
        })
        .collect();
    let file = folder.join("sign-update.cmd");
    fs::write(&file, filled.join("\r\n")).unwrap();
    let output = Command::new(&file)
        .env("UNATTENDED", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    text(&output.stdout) + &text(&output.stderr)
}

fn protect(plain: &[u8]) -> Vec<u8> {
    let mut plain = plain.to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: on success Windows hands over a buffer of that size, to be freed with LocalFree.
    unsafe {
        CryptProtectData(&input, None, None, None, None, 0, &mut output).unwrap();
        let kept = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        kept
    }
}
