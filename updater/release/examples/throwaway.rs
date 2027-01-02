//! Announces versions with a throwaway key, for trying updates with builds that have the feature
//! `test-updates`. Writes FOLDER/VERSION.txt for each and the public key to FOLDER/key.txt.
//!
//!     throwaway FOLDER ADDRESS VERSION=PACKAGE[,PACKAGE...]...

use std::fs;
use std::path::Path;

use minisign::{KeyAlgorithm, KeyPair};
use sanderling_release::{Urgency, announce, sign};
use semver::Version;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [folder, address, versions @ ..] = &arguments[..] else {
        return Err("throwaway FOLDER ADDRESS VERSION=PACKAGE[,PACKAGE...]...".into());
    };
    let folder = Path::new(folder);
    let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)?;
    fs::write(folder.join("key.txt"), pair.pk.to_base64())?;
    for one in versions {
        let (version, packages) = one.split_once('=').ok_or("VERSION=PACKAGE")?;
        let packages: Vec<&Path> = packages.split(',').map(Path::new).collect();
        let urgency = Urgency {
            is_urgent: false,
            oldest_safe: Version::new(0, 0, 1),
        };
        let news = announce(&Version::parse(version)?, address, &packages, urgency)?;
        let text = sign(&pair.sk, &serde_json::to_string(&news)?)?;
        fs::write(folder.join(format!("{version}.txt")), text)?;
    }
    Ok(())
}
