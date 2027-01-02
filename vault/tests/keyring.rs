//! With the real keyring of the system. It is not run by default, as it leaves a key there. On Linux,
//! vault/tests/keyring.sh runs it with a keyring of its own.

use std::path::PathBuf;

use sanderling_vault::{Options, Status};

/// Says what became of a profile's key: `KEYRING_FOLDER` is the profile, and `KEYRING_SEALED` a file
/// that is made if it is not there, and read otherwise.
#[test]
#[ignore = "it leaves a key in the keyring"]
fn a_real_keyring() {
    let folder = PathBuf::from(std::env::var_os("KEYRING_FOLDER").unwrap());
    let file = folder.join("sealed");
    let started = std::time::Instant::now();
    sanderling_vault::start(Options {
        folder: folder.clone(),
        may_make: true,
        may_seal: true,
    });
    let status = sanderling_vault::status();
    let took = started.elapsed();
    let content = if file.exists() {
        format!(
            "{:?}",
            sanderling_vault::read(&file).map(|bytes| bytes == b"secret")
        )
    } else if status == Status::On {
        std::fs::write(&file, sanderling_vault::seal(b"secret").unwrap()).unwrap();
        "written".into()
    } else {
        "nothing".into()
    };
    println!("RESULT {status:?} {content} {} ms", took.as_millis());
}
