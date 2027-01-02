//! Makes what updates are made of: packages, the announcement of a version, and its signature.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use minisign::{KeyPair, SecretKey};
use mzstd::{Compressor, EncoderConfig, LdmParams, Level, LongDistanceMatching, StreamConfig};
use sanderling_updater::announcement::{Announcement, CHANNEL, PRODUCT, Package, now, sha256};
use sanderling_updater::whole::{APPIMAGE_ARM64, APPIMAGE_X64};
use semver::Version;
use tar::{Builder, EntryType, Header};

/// What the names of packages end with.
pub const ENDING: &str = ".tar.zst";
/// The strongest that does not need more memory for unpacking. It takes a minute.
const LEVEL: i32 = 19;

/// How long an announcement counts. Before that ends, there must be a new version, or the same
/// one has to be announced and signed again.
pub const LIFETIME: Duration = Duration::from_secs(90 * 24 * 3600);

/// Packs a folder. The same files always give the same package, so that others can check that it
/// was made from this source.
pub fn pack(folder: &Path, to: &Path) -> io::Result<()> {
    let config = EncoderConfig::new()
        .with_level(Level::try_from(LEVEL).map_err(io::Error::other)?)
        .with_checksum(true)
        .with_long_distance_matching(LongDistanceMatching::Enabled(LdmParams::default()));
    let mut compressor = Compressor::new(config).map_err(io::Error::other)?;
    let compressed = compressor.writer(File::create(to)?, StreamConfig::default());
    let mut archive = Builder::new(compressed);
    add(&mut archive, folder, "")?;
    let compressed = archive.into_inner()?;
    compressed
        .finish()
        .map_err(|error| error.into_error())?
        .sync_all()
}

fn add(archive: &mut Builder<impl Write>, folder: &Path, name: &str) -> io::Result<()> {
    let mut entries = fs::read_dir(folder)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let own = entry.file_name();
        let own = own.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        let name = format!("{name}{own}");
        let kind = entry.file_type()?;
        let mut header = Header::new_gnu();
        header.set_mtime(0);
        if kind.is_dir() {
            header.set_entry_type(EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            let name = format!("{name}/");
            archive.append_data(&mut header, &name, io::empty())?;
            add(archive, &entry.path(), &name)?;
        } else if kind.is_file() {
            let file = File::open(entry.path())?;
            header.set_entry_type(EntryType::Regular);
            header.set_mode(mode(&file)?);
            header.set_size(file.metadata()?.len());
            archive.append_data(&mut header, &name, file)?;
        } else {
            // The browser does not unpack links either.
            return Err(io::Error::other(format!("{name} is a link")));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn mode(file: &File) -> io::Result<u32> {
    use std::os::unix::fs::PermissionsExt;
    let is_program = file.metadata()?.permissions().mode() & 0o111 != 0;
    Ok(if is_program { 0o755 } else { 0o644 })
}

#[cfg(not(unix))]
fn mode(_: &File) -> io::Result<u32> {
    Ok(0o644)
}

/// How much people need a version.
pub struct Urgency {
    /// Whether to ask them for a restart right away.
    pub is_urgent: bool,
    /// The oldest version that the browser may still go back to.
    pub oldest_safe: Version,
}

/// Describes a version, given its packages, such as `sanderling-0.1.0-windows-x64.tar.zst`, and
/// its AppImages.
/// `place` is the address of the folder they can be fetched from.
pub fn announce(
    version: &Version,
    place: &str,
    packages: &[&Path],
    urgency: Urgency,
) -> Result<Announcement, String> {
    let start = format!("{PRODUCT}-{version}-");
    let mut found = BTreeMap::new();
    for path in packages {
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.ok_or("a package has no name")?;
        let system = name.strip_prefix(&start).and_then(|name| match name {
            // People download the same files.
            "x86_64.AppImage" => Some(APPIMAGE_X64),
            "aarch64.AppImage" => Some(APPIMAGE_ARM64),
            name => name.strip_suffix(ENDING),
        });
        let system =
            system.ok_or_else(|| format!("{name} should be called {start}SYSTEM{ENDING}"))?;
        let content = fs::read(path).map_err(|error| format!("{name}: {error}"))?;
        let package = Package {
            url: format!("{}/{name}", place.trim_end_matches('/')),
            size: content.len() as u64,
            sha256: sha256(&content),
        };
        if !package.is_sound() {
            return Err(format!("the browser would not fetch {}", package.url));
        }
        found.insert(system.to_owned(), package);
    }
    if urgency.oldest_safe > *version {
        return Err(format!(
            "{} is newer than this version",
            urgency.oldest_safe
        ));
    }
    if found.is_empty() {
        return Err("there are no packages".into());
    }
    Ok(Announcement {
        product: PRODUCT.into(),
        channel: CHANNEL.into(),
        version: version.clone(),
        is_urgent: urgency.is_urgent,
        oldest_safe: urgency.oldest_safe,
        expires: now() + LIFETIME.as_secs(),
        packages: found,
    })
}

/// The text that the browser reads: the signature, then what it is for.
pub fn sign(key: &SecretKey, content: &str) -> minisign::Result<String> {
    let signature = minisign::sign(None, key, content.as_bytes(), None, None)?.into_string();
    Ok(format!("{}\n{content}", signature.trim_end()))
}

/// Writes a new key and its public one next to it. Without a password, it asks for one.
pub fn make_key(path: &Path, password: Option<String>) -> Result<String, String> {
    let public = path.with_extension("pub");
    if path.exists() || public.exists() {
        return Err(format!("{} is already there", path.display()));
    }
    let algorithm = minisign::KeyAlgorithm::Ed25519;
    let pair = KeyPair::generate_encrypted_keypair(algorithm, password)
        .map_err(|error| error.to_string())?;
    let write = |path: &Path, text: String| {
        let file = File::create_new(path).and_then(|mut file| {
            keep_private(&file)?;
            file.write_all(text.as_bytes())
        });
        file.map_err(|error| format!("{}: {error}", path.display()))
    };
    let secret = pair.sk.to_box(Some("Sanderling's secret key for updates"));
    write(
        path,
        secret.map_err(|error| error.to_string())?.into_string(),
    )?;
    let text = pair.pk.to_box().map_err(|error| error.to_string())?;
    write(&public, text.into_string())?;
    Ok(pair.pk.to_base64())
}

#[cfg(unix)]
fn keep_private(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

/// On Windows other users cannot read a user's own folders.
#[cfg(not(unix))]
fn keep_private(_: &File) -> io::Result<()> {
    Ok(())
}
