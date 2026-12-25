//! Signs an announcement the way the person who releases does it, with `packaging/sign-update.cmd`
//! and a password that Windows keeps encrypted.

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
    fs::write(work.join("sanderling-1.2.3-windows-x64.tar.zst"), PACKAGE).unwrap();

    let output = sign(&folder, &sha256(b"another"));
    assert!(output.contains("STOPPED"), "{output}");
    assert!(!work.join("preview.txt").exists());

    let output = sign(&folder, &sha256(PACKAGE));
    assert!(output.contains("DONE"), "{output}");
    assert!(!output.contains("a password"));
    let source = Source {
        address: String::new(),
        keys: vec![PublicKey::from_base64(&public).unwrap()],
    };
    let news = source
        .read(&fs::read(work.join("preview.txt")).unwrap())
        .unwrap();
    assert_eq!(news.version.to_string(), "1.2.3");
    assert!(news.packages["windows-x64"].is(PACKAGE));
    let _ = fs::remove_dir_all(&folder);
}

/// Runs the script without its download. Returns what it says.
fn sign(folder: &Path, hash: &str) -> String {
    let script = include_str!("../../../packaging/sign-update.cmd");
    let filled: Vec<String> = script
        .lines()
        .filter(|line| !line.contains("curl.exe"))
        .map(|line| {
            if line.starts_with("set VERSION=") {
                "set VERSION=1.2.3".into()
            } else if line.starts_with("set SHA256=") {
                format!("set SHA256={hash}")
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
