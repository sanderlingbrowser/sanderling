//! From a key to an installed update, and everything that must not be installed.

use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

use minisign::{KeyAlgorithm, KeyPair, SecretKey};
use mzstd::Compressor;
use sanderling_release::{Urgency, announce, make_key, pack, sign};
use sanderling_updater::announcement::{Announcement, FOR_ARM, Package, SYSTEM, Source};
use sanderling_updater::install::{Installation, unpack};
use sanderling_updater::{LAUNCHER, PROGRAM, PublicKey};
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

/// The version for x64 takes the package for ARM on a computer with such a processor, and its own if there is none.
#[test]
fn moves_to_arm() {
    let folder = Folder::new("arm");
    let installation = Installation::new(folder.join("installed"));
    let package = |name: &str| Package {
        url: format!("https://example.com/{name}"),
        size: 1,
        sha256: "0".repeat(64),
    };
    let mut packages: BTreeMap<_, _> = [FOR_ARM, SYSTEM]
        .map(|name| (name.to_owned(), package(name)))
        .into();
    let own = package(SYSTEM);
    assert_eq!(installation.package_on(&packages, false), Some(&own));
    assert_eq!(
        installation.package_on(&packages, true),
        Some(&package(FOR_ARM))
    );
    if SYSTEM != FOR_ARM {
        packages.remove(FOR_ARM);
        assert_eq!(installation.package_on(&packages, true), Some(&own));
    }
    packages.clear();
    assert_eq!(installation.package_on(&packages, true), None);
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
        Compressor::default()
            .compress(&archive.into_inner().unwrap())
            .unwrap()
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

/// Programs that say which version they are, as the browser does.
#[cfg(unix)]
fn write_program(file: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("#!/bin/sh\necho Sanderling {version}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn runs(file: &Path) -> String {
    let output = std::process::Command::new(file).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[cfg(unix)]
fn only_file(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().count() == 1
}

#[test]
#[cfg(unix)]
fn updates_an_appimage() {
    let folder = Folder::new("appimage");
    // Whatever name the user has given it.
    let file = folder.join("apps/My browser.AppImage");
    write_program(&file, "1.0.0");
    let next = |version: &str| {
        let next = folder.join("new.AppImage");
        write_program(&next, version);
        fs::read(next).unwrap()
    };
    let copy = Installation::of_appimage(file.clone(), &folder.join("data"));
    assert!(copy.is_replaceable());
    assert_eq!(copy.begin(&v("1.0.0")).unwrap(), None);
    assert!(copy.wants(&v("1.1.0")));

    // One that does not run here, or is not what it should be, changes nothing.
    assert!(copy.install(&v("1.1.0"), &b"no program"[..]).is_err());
    assert!(copy.install(&v("1.1.0"), next("1.0.5").as_slice()).is_err());
    assert_eq!(runs(&file), "Sanderling 1.0.0");
    assert!(only_file(&folder.join("apps")));
    assert_eq!(copy.state().current, Some(v("1.0.0")));

    copy.install(&v("1.1.0"), next("1.1.0").as_slice()).unwrap();
    assert_eq!(runs(&file), "Sanderling 1.1.0");
    assert!(copy.is_there(&v("1.1.0")));
    // The old one still runs, and ends.
    copy.has_started(&v("1.0.0")).unwrap();
    assert!(!copy.state().is_proven);

    // It works.
    assert_eq!(copy.begin(&v("1.1.0")).unwrap(), None);
    copy.has_started(&v("1.1.0")).unwrap();
    assert!(!copy.root().join("previous").exists());
    assert!(only_file(&folder.join("apps")));

    // This one does not.
    copy.install(&v("1.2.0"), next("1.2.0").as_slice()).unwrap();
    for _ in 0..3 {
        assert_eq!(copy.begin(&v("1.2.0")).unwrap(), None);
    }
    let program = copy.begin(&v("1.2.0")).unwrap().unwrap();
    assert_eq!(runs(&program), "Sanderling 1.1.0");
    assert_eq!(program, fs::canonicalize(&file).unwrap());
    assert_eq!(copy.begin(&v("1.1.0")).unwrap(), None);
    assert!(!copy.wants(&v("1.2.0")));
    assert!(copy.wants(&v("1.3.0")));
    copy.has_started(&v("1.1.0")).unwrap();
    assert!(only_file(&folder.join("apps")));

    // Somebody downloads one and puts it there.
    write_program(&file, "2.0.0");
    assert_eq!(copy.begin(&v("2.0.0")).unwrap(), None);
    assert_eq!(copy.state().current, Some(v("2.0.0")));
    assert!(copy.state().is_proven);
}

#[test]
#[cfg(unix)]
fn never_goes_back_to_an_unsafe_appimage() {
    let folder = Folder::new("unsafe-appimage");
    let file = folder.join("apps/browser");
    write_program(&file, "1.0.0");
    let copy = Installation::of_appimage(file.clone(), &folder.join("data"));
    copy.begin(&v("1.0.0")).unwrap();
    let new = folder.join("new");
    write_program(&new, "1.1.0");
    copy.install(&v("1.1.0"), fs::File::open(new).unwrap())
        .unwrap();
    let news = Announcement {
        product: "sanderling".into(),
        channel: "preview".into(),
        version: v("1.1.0"),
        is_urgent: true,
        oldest_safe: v("1.1.0"),
        expires: u64::MAX,
        packages: Default::default(),
    };
    copy.has_read(&news).unwrap();
    for _ in 0..6 {
        assert_eq!(copy.begin(&v("1.1.0")).unwrap(), None);
    }
    assert_eq!(runs(&file), "Sanderling 1.1.0");
}

/// Only on Linux, as macOS wants a signature.
#[test]
#[cfg(target_os = "linux")]
fn updates_an_app() {
    const INSIDE: &str = "Contents/MacOS/sanderling";
    let folder = Folder::new("app");
    let bundle = folder.join("Applications/Sanderling.app");
    write_program(&bundle.join(INSIDE), "1.0.0");
    assert_eq!(
        sanderling_updater::whole::bundle(&bundle.join(INSIDE)),
        Some(bundle.clone())
    );
    assert_eq!(
        sanderling_updater::whole::bundle(&folder.join("a/b/c/sanderling")),
        None
    );
    let package = |version: &str| {
        let files = folder.join(&format!("files-{version}"));
        write_program(&files.join("Sanderling.app").join(INSIDE), version);
        let package = folder.join("new.tar.zst");
        pack(&files, &package).unwrap();
        fs::read(package).unwrap()
    };
    let copy = Installation::of_bundle(bundle.clone(), &folder.join("data"));
    assert_eq!(copy.begin(&v("1.0.0")).unwrap(), None);
    let running = copy.hold(&v("1.0.0")).unwrap();

    let new = package("1.1.0");
    assert!(copy.install(&v("1.1.0"), &new[..new.len() / 2]).is_err());
    assert!(!copy.is_there(&v("1.1.0")));
    copy.install(&v("1.1.0"), new.as_slice()).unwrap();
    assert!(copy.is_there(&v("1.1.0")));
    // It waits for the browser to end.
    assert!(!copy.apply().unwrap());
    assert_eq!(runs(&bundle.join(INSIDE)), "Sanderling 1.0.0");
    copy.has_started(&v("1.0.0")).unwrap();
    drop(running);
    assert!(copy.apply().unwrap());
    assert!(!copy.apply().unwrap());
    assert_eq!(runs(&bundle.join(INSIDE)), "Sanderling 1.1.0");
    assert_eq!(copy.begin(&v("1.1.0")).unwrap(), None);
    copy.has_started(&v("1.1.0")).unwrap();
    assert!(!copy.root().join("previous").exists());

    // The browser was killed, so the next start puts it in place.
    copy.install(&v("1.2.0"), package("1.2.0").as_slice())
        .unwrap();
    let program = copy.begin(&v("1.1.0")).unwrap().unwrap();
    assert_eq!(runs(&program), "Sanderling 1.2.0");
    // And that one does not work.
    for _ in 0..3 {
        assert_eq!(copy.begin(&v("1.2.0")).unwrap(), None);
    }
    let program = copy.begin(&v("1.2.0")).unwrap().unwrap();
    assert_eq!(runs(&program), "Sanderling 1.1.0");
    assert_eq!(copy.begin(&v("1.1.0")).unwrap(), None);
    assert!(!copy.wants(&v("1.2.0")));
    copy.has_started(&v("1.1.0")).unwrap();
    assert!(only_file(&folder.join("Applications")));
    assert!(!copy.root().join("failed").exists());
}

/// What comes after the last preview of 0.1 reaches everybody, and can be taken back.
#[test]
fn goes_on_to_the_next_number() {
    for (number, next) in ["0.2.0", "0.2.0-preview.1"].into_iter().enumerate() {
        for old in ["0.1.0-preview.2", "0.1.0-preview.9", "0.1.0-preview.32"] {
            let folder = Folder::new(&format!("next-{number}-{old}"));
            let installation = Installation::new(folder.join("installed"));
            folder.install(&installation, old);
            installation.has_started(&v(old)).unwrap();

            let package = folder.package(next);
            let safe = Urgency {
                is_urgent: false,
                oldest_safe: v("0.1.0-preview.2"),
            };
            let place = "https://example.com/files/";
            let (key, public) = key();
            let notice = announce(&v(next), place, &[&package], safe).unwrap();
            let text = signed(&key, &notice);
            let notice = source(&[&public]).read(text.as_bytes()).unwrap();
            installation.has_read(&notice).unwrap();
            assert!(installation.wants(&notice.version), "{old} to {next}");
            let content = fs::File::open(&package).unwrap();
            installation.install(&notice.version, content).unwrap();
            let program = |version: &str| Some(installation.folder(&v(version)).join(PROGRAM));
            // It never starts well.
            for _ in 0..3 {
                assert_eq!(installation.choose(), program(next));
            }
            assert_eq!(installation.choose(), program(old), "{next} to {old}");
            assert!(!installation.wants(&v(next)));
            // Its repair does.
            folder.install(&installation, "0.2.1");
            assert_eq!(installation.choose(), program("0.2.1"));
            installation.has_started(&v("0.2.1")).unwrap();
            for older in ["0.1.0-preview.33", "0.2.0-preview.9", "0.2.0"] {
                assert!(!installation.wants(&v(older)), "{older}");
            }
        }
    }
}
