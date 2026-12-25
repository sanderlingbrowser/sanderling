//! See updater/README.md for how a release is made with it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use minisign::{PublicKey, SecretKey};
use sanderling_release::{Urgency, announce, make_key, pack, sign};
use sanderling_updater::announcement::{Announcement, Source, now};
use semver::Version;

const USAGE: &str = "\
usage: sanderling-release keygen FILE
           makes a key for signing updates, FILE, and its public key, FILE with the ending .pub
       sanderling-release pack FOLDER FILE.tar.zst
           makes a package from the files of one version
       sanderling-release announce [--urgent] VERSION OLDEST_SAFE ADDRESS PACKAGE...
           writes announcement.json next to the first package. --urgent asks people for a restart
           right away. The browser never goes back to a version before OLDEST_SAFE. ADDRESS is
           the folder that people get the packages from
       sanderling-release sign KEY ANNOUNCEMENT
           checks the packages next to the announcement and writes the signed preview.txt. On
           Windows the password can be in a file next to KEY with the ending .password, encrypted
           for this account";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match run(&arguments) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[&str]) -> Result<String, String> {
    match arguments {
        ["keygen", file] => {
            let public = make_key(Path::new(file), None)?;
            Ok(format!(
                "\nThe secret key is in {file}. Never give it to anyone, and keep a copy and its \
                 password somewhere safe.\n\nThis is the public key, for packaging/update-keys.txt:\
                 \n{public}"
            ))
        }
        ["pack", folder, file] => {
            pack(Path::new(folder), Path::new(file)).map_err(|error| error.to_string())?;
            Ok(format!("wrote {file}"))
        }
        ["announce", "--urgent", version, safe, place, packages @ ..] => {
            write_announcement(version, safe, place, packages, true)
        }
        ["announce", version, safe, place, packages @ ..] => {
            write_announcement(version, safe, place, packages, false)
        }
        ["sign", key, announcement] => sign_file(Path::new(key), Path::new(announcement)),
        _ => Err(USAGE.into()),
    }
}

fn write_announcement(
    version: &str,
    oldest_safe: &str,
    place: &str,
    packages: &[&str],
    is_urgent: bool,
) -> Result<String, String> {
    let read = |version: &str| {
        Version::parse(version.trim_start_matches('v'))
            .map_err(|error| format!("{version}: {error}"))
    };
    let version = read(version)?;
    let urgency = Urgency {
        is_urgent,
        oldest_safe: read(oldest_safe)?,
    };
    let packages: Vec<&Path> = packages.iter().map(Path::new).collect();
    let announcement = announce(&version, place, &packages, urgency)?;
    let text = serde_json::to_string_pretty(&announcement).map_err(|error| error.to_string())?;
    let folder = packages[0].parent().unwrap_or(Path::new(""));
    let file = folder.join("announcement.json");
    fs::write(&file, text).map_err(|error| format!("{}: {error}", file.display()))?;
    Ok(format!("wrote {}", file.display()))
}

fn sign_file(key: &Path, file: &Path) -> Result<String, String> {
    let content =
        fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))?;
    let announcement: Announcement =
        serde_json::from_str(&content).map_err(|error| error.to_string())?;
    let folder = file.parent().unwrap_or(Path::new(""));
    println!("Sanderling {}", announcement.version);
    println!("never goes back before {}", announcement.oldest_safe);
    let days = announcement.expires.saturating_sub(now()) / (24 * 3600);
    println!("counts for {days} days, and has to be replaced before that");
    if announcement.is_urgent {
        println!("shown to people as a security update");
    }
    for (system, package) in &announcement.packages {
        let name = package.url.rsplit('/').next().unwrap_or_default();
        let content = fs::read(folder.join(name)).map_err(|error| format!("{name}: {error}"))?;
        if !package.is_sound() || !package.is(&content) {
            return Err(format!(
                "{name} is not the file that the announcement describes"
            ));
        }
        println!("{system}: {}\n  SHA-256 {}", package.url, package.sha256);
    }

    let password = kept_password(&key.with_extension("password"))?;
    if password.is_none() {
        println!("\nTo sign this, give the password of the key.");
    }
    let key = SecretKey::from_file(key, password).map_err(|error| error.to_string())?;
    let text = sign(&key, &content).map_err(|error| error.to_string())?;

    // With the browser's own code, so that a mistake shows here and not at people's homes.
    let public = PublicKey::from_secret_key(&key).map_err(|error| error.to_string())?;
    let public = minisign_key(&public)?;
    let own = Source {
        address: String::new(),
        keys: vec![public],
    };
    own.read(text.as_bytes())?;
    let is_known = Source::of_this_build().is_some_and(|known| known.read(text.as_bytes()).is_ok());
    let signed: PathBuf = folder.join("preview.txt");
    fs::write(&signed, text).map_err(|error| format!("{}: {error}", signed.display()))?;
    let warning = if is_known {
        ""
    } else {
        "\nCareful: its key is not in packaging/update-keys.txt, so browsers from this source \
         will refuse it."
    };
    Ok(format!("wrote {}{warning}", signed.display()))
}

/// Reads a password that Windows keeps encrypted for the account that this runs under. None if
/// there is no such file.
#[cfg(windows)]
fn kept_password(file: &Path) -> Result<Option<String>, String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    if !file.exists() {
        return Ok(None);
    }
    let explain = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
    let mut kept = fs::read(file).map_err(|error| explain(&error))?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: kept.len() as u32,
        pbData: kept.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: on success Windows hands over a buffer of that size, to be freed with LocalFree.
    let password = unsafe {
        CryptUnprotectData(&input, None, None, None, None, flags, &mut output)
            .map_err(|error| explain(&error))?;
        let password = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        password
    };
    let password = String::from_utf8(password).map_err(|_| explain(&"not a password"))?;
    Ok(Some(password))
}

#[cfg(not(windows))]
fn kept_password(_: &Path) -> Result<Option<String>, String> {
    Ok(None)
}

fn minisign_key(key: &PublicKey) -> Result<sanderling_updater::PublicKey, String> {
    sanderling_updater::PublicKey::from_base64(&key.to_base64()).map_err(|error| error.to_string())
}
