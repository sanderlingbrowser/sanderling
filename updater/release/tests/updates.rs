//! From a key to an installed update, and everything that must not be installed.

use std::fs;
use std::path::{Path, PathBuf};

use minisign::{KeyAlgorithm, KeyPair, SecretKey};
use sanderling_release::{Urgency, announce, make_key, pack, sign};
use sanderling_updater::announcement::{Announcement, SYSTEM, Source};
use sanderling_updater::install::{Installation, unpack};
use sanderling_updater::{LAUNCHER, PROGRAM, PublicKey, bundle};
use semver::Version;
use tar::{Builder, EntryType, Header};

/// A folder of its own for each test, which goes away with it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("sanderling-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A package with a browser that only has its version in it.
    fn package(&self, version: &str) -> PathBuf {
        let folder = self.join(&format!("files-{version}"));
        fs::create_dir_all(folder.join("lists")).unwrap();
        fs::write(folder.join(PROGRAM), version).unwrap();
        fs::write(folder.join(LAUNCHER), format!("launcher {version}")).unwrap();
        fs::write(folder.join("lists/easylist.txt"), "a list").unwrap();
        let package = self.join(&format!("sanderling-{version}-{SYSTEM}.tar.zst"));
        pack(&folder, &package).unwrap();
        package
    }

    fn install(&self, installation: &Installation, version: &str) {
        let package = fs::File::open(self.package(version)).unwrap();
        installation.install(&v(version), package).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn v(version: &str) -> Version {
    Version::parse(version).unwrap()
}

fn urgency(is_urgent: bool) -> Urgency {
    Urgency {
        is_urgent,
        oldest_safe: v("0.1.0"),
    }
}

fn key() -> (SecretKey, PublicKey) {
    let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
    let public = PublicKey::from_base64(&pair.pk.to_base64()).unwrap();
    (pair.sk, public)
}

fn source(keys: &[&PublicKey]) -> Source {
    Source {
        address: String::new(),
        keys: keys.iter().map(|key| (*key).clone()).collect(),
    }
}

fn signed(key: &SecretKey, announcement: &Announcement) -> String {
    sign(key, &serde_json::to_string(announcement).unwrap()).unwrap()
}

#[test]
fn only_our_signature_counts() {
    let folder = Folder::new("signature");
    let package = folder.package("0.2.0");
    let place = "https://example.com/files/";
    let ours = announce(&v("0.2.0"), place, &[&package], urgency(true)).unwrap();
    let (key, public) = key();
    let (spare, spare_public) = self::key();
    let (stranger, _) = self::key();
    let source = source(&[&public, &spare_public]);

    let text = signed(&key, &ours);
    assert_eq!(source.read(text.as_bytes()).unwrap(), ours);
    assert_eq!(source.read(signed(&spare, &ours).as_bytes()).unwrap(), ours);
    assert!(source.read(signed(&stranger, &ours).as_bytes()).is_err());

    // Any change, wherever it is.
    for (from, to) in [
        ("0.2.0", "0.3.0"),
        ("example.com", "evil.com"),
        ("true", "false"),
    ] {
        let changed = text.replace(from, to);
        assert_ne!(changed, text);
        assert!(source.read(changed.as_bytes()).is_err());
    }
    let mut bytes = text.clone().into_bytes();
    // After the first line, which is a comment that nobody relies on.
    for index in text.find('\n').unwrap() + 1..bytes.len() {
        bytes[index] ^= 1;
        assert!(source.read(&bytes).is_err(), "byte {index}");
        bytes[index] ^= 1;
    }
    for length in 0..text.len() {
        assert!(source.read(&bytes[..length]).is_err());
    }
    assert!(source.read(&[text.as_bytes(), b" "].concat()).is_err());
    assert!(source.read(&vec![b'\n'; 1 << 20]).is_err());

    // Signed by us, but for something else.
    let other = Announcement {
        product: "something".into(),
        ..ours.clone()
    };
    assert!(source.read(signed(&key, &other).as_bytes()).is_err());

    // Signed by us, but long ago.
    let old = Announcement {
        expires: 1_700_000_000,
        ..ours.clone()
    };
    assert!(source.read(signed(&key, &old).as_bytes()).is_err());

    let described = &ours.packages[SYSTEM];
    let mut content = fs::read(&package).unwrap();
    assert!(described.is(&content));
    content[100] ^= 1;
    assert!(!described.is(&content));
    // Not over an open connection, even though the hash would show a change.
    assert!(
        announce(
            &v("0.2.0"),
            "http://example.com",
            &[&package],
            urgency(false)
        )
        .is_err()
    );
}

#[test]
fn keys_have_passwords() {
    let folder = Folder::new("keys");
    let file = folder.join("update.key");
    let public = make_key(&file, Some("a password".into())).unwrap();
    assert!(PublicKey::from_base64(&public).is_ok());
    // It must not write over a key, which cannot be made again.
    assert!(make_key(&file, Some("another".into())).is_err());
    assert!(SecretKey::from_file(&file, Some("wrong".into())).is_err());
    let key = SecretKey::from_file(&file, Some("a password".into())).unwrap();
    assert!(sign(&key, "text").is_ok());
}

#[test]
fn updates_and_goes_back() {
    let folder = Folder::new("install");
    let root = folder.join("installed");
    let installation = Installation::new(root.clone());
    let program = |version: &str| installation.folder(&v(version)).join(PROGRAM);
    folder.install(&installation, "0.1.0");
    installation.place_programs(&v("0.1.0")).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(PROGRAM)).unwrap(),
        "launcher 0.1.0"
    );
    assert_eq!(installation.choose(), Some(program("0.1.0")));
    let (found, version) = Installation::of(&program("0.1.0")).unwrap();
    assert_eq!((&found, version), (&installation, v("0.1.0")));
    // A folder that somebody unpacked is not ours to change.
    assert_eq!(
        Installation::of(&folder.join("files-0.1.0").join(PROGRAM)),
        None
    );

    // An older version, or the same, is no update.
    assert!(!installation.wants(&v("0.0.9")));
    assert!(!installation.wants(&v("0.1.0")));
    assert!(!installation.wants(&v("0.1.0-preview.3")));
    assert!(installation.wants(&v("0.2.0")));

    // Links that go to the old version, which is still running, are no failures.
    folder.install(&installation, "0.2.0");
    for _ in 0..10 {
        assert_eq!(installation.choose(), Some(program("0.2.0")));
        installation.was_no_try(&v("0.2.0")).unwrap();
    }

    // It does not start, so the one before comes back and stays.
    for _ in 0..3 {
        assert_eq!(installation.choose(), Some(program("0.2.0")));
    }
    for _ in 0..5 {
        assert_eq!(installation.choose(), Some(program("0.1.0")));
    }
    assert!(!installation.wants(&v("0.2.0")));
    assert!(installation.wants(&v("0.2.1")));
    // The launcher is still the one that worked.
    assert_eq!(
        fs::read_to_string(root.join(PROGRAM)).unwrap(),
        "launcher 0.1.0"
    );

    // This one starts.
    let running = installation.hold(&v("0.1.0")).unwrap();
    folder.install(&installation, "0.2.1");
    assert_eq!(installation.choose(), Some(program("0.2.1")));
    installation.has_started(&v("0.2.1")).unwrap();
    assert_eq!(
        fs::read_to_string(root.join(PROGRAM)).unwrap(),
        "launcher 0.2.1"
    );
    assert!(!program("0.2.0").exists());
    for _ in 0..5 {
        assert_eq!(installation.choose(), Some(program("0.2.1")));
    }

    // Two updates later the first one still runs, and keeps its files until it ends.
    folder.install(&installation, "0.3.0");
    installation.has_started(&v("0.3.0")).unwrap();
    assert!(program("0.1.0").exists());
    assert!(installation.remove().is_err());
    assert!(program("0.3.0").exists());
    drop(running);
    installation.clean_up();
    assert!(!program("0.1.0").exists());
    assert!(program("0.2.1").exists());

    // Without a state, the newest that is there.
    fs::write(root.join("state.json"), "{\"cur").unwrap();
    assert_eq!(installation.choose(), Some(program("0.3.0")));

    // What somebody else has put there stays.
    fs::write(root.join("mine.txt"), "mine").unwrap();
    installation.remove().unwrap();
    let left: Vec<_> = fs::read_dir(&root).unwrap().flatten().collect();
    assert_eq!(left.len(), 1);
    assert!(installation.remove().is_err());
}

#[test]
fn never_goes_back_to_a_hole() {
    let folder = Folder::new("safe");
    let installation = Installation::new(folder.join("installed"));
    folder.install(&installation, "0.1.0");
    let package = folder.package("0.2.0");
    let mut announcement = announce(
        &v("0.2.0"),
        "https://example.com",
        &[&package],
        urgency(true),
    )
    .unwrap();
    announcement.oldest_safe = v("0.2.0");
    installation.has_read(&announcement).unwrap();
    // An announcement from before does not lower it.
    announcement.oldest_safe = v("0.1.0");
    installation.has_read(&announcement).unwrap();
    folder.install(&installation, "0.2.0");
    let new = installation.folder(&v("0.2.0")).join(PROGRAM);
    for _ in 0..10 {
        assert_eq!(installation.choose().as_ref(), Some(&new));
    }
    assert!(!installation.give_up());
    // The way out is a newer version.
    assert!(installation.wants(&v("0.2.1")));
}

#[test]
fn a_broken_package_changes_nothing() {
    let folder = Folder::new("broken");
    let installation = Installation::new(folder.join("installed"));
    folder.install(&installation, "0.1.0");
    let whole = fs::read(folder.package("0.2.0")).unwrap();
    let old = installation.state();
    for length in [0, 10, whole.len() / 2, whole.len() - 1] {
        assert!(installation.install(&v("0.2.0"), &whole[..length]).is_err());
        assert_eq!(installation.state(), old);
    }
    installation.clean_up();
    let versions = fs::read_dir(folder.join("installed/versions")).unwrap();
    assert_eq!(versions.count(), 1);
}

#[test]
fn nothing_leaves_the_folder() {
    let folder = Folder::new("paths");
    let packed = |name: &str, kind: EntryType| {
        let mut header = Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(0o644);
        // Written by hand, as the tar library refuses such names.
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        if kind == EntryType::Symlink {
            header.set_link_name("/etc").unwrap();
        }
        header.set_cksum();
        let mut archive = Builder::new(Vec::new());
        archive.append(&header, std::io::empty()).unwrap();
        zstd::encode_all(archive.into_inner().unwrap().as_slice(), 1).unwrap()
    };
    let to = folder.join("a/b");
    let good = packed("inside/file.txt", EntryType::Regular);
    unpack(good.as_slice(), &to).unwrap();
    for name in [
        "../out",
        "x/../../out",
        "/tmp/out",
        "C:out",
        "x\\..\\..\\out",
        "file. ",
        "f:stream",
    ] {
        let bad = packed(name, EntryType::Regular);
        assert!(unpack(bad.as_slice(), &to).is_err(), "{name}");
    }
    let link = packed("link", EntryType::Symlink);
    assert!(unpack(link.as_slice(), &to).is_err());
    assert!(!folder.join("a/out").exists());
}

#[test]
fn replaces_bundles() {
    let folder = Folder::new("bundle");
    let make = |root: &Path, text: &str| {
        let programs = root.join("Sanderling.app/Contents/MacOS");
        fs::create_dir_all(&programs).unwrap();
        fs::write(programs.join("sanderling"), text).unwrap();
    };
    make(&folder.join("Applications"), "old");
    make(&folder.join("new"), "new");
    let package = folder.join("new.tar.zst");
    pack(&folder.join("new"), &package).unwrap();
    let content = fs::read(package).unwrap();

    let program = folder.join("Applications/Sanderling.app/Contents/MacOS/sanderling");
    let bundle = bundle::of(&program).unwrap();
    assert!(bundle::of(&folder.join("a/b/c/sanderling")).is_none());
    assert!(bundle::replace(&bundle, &content[..content.len() / 2]).is_err());
    assert_eq!(fs::read_to_string(&program).unwrap(), "old");
    bundle::replace(&bundle, content.as_slice()).unwrap();
    assert_eq!(fs::read_to_string(&program).unwrap(), "new");
    assert_eq!(
        fs::read_dir(folder.join("Applications")).unwrap().count(),
        1
    );
}
