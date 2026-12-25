//! Keeps the user signed in: the other browser hands its cookies over.
//!
//! No program can read them from the other browser's files, and it should stay that way. But the
//! browser gives them to an extension that the user adds. So Sanderling writes a small extension
//! into a folder, the user adds it, and it sends the cookies to a port that only this computer can
//! reach, with a secret that only this extension knows. Then it removes itself. The cookies never
//! touch the disk on the way.

use std::cell::Cell;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cookie::time::OffsetDateTime;
use cookie::{Cookie, SameSite};
use net_traits::pub_domains::reg_suffix;
use serde::Deserialize;
use servo::{EventLoopWaker, Servo};
use url::Url;

const MANIFEST: &str = include_str!("helper/manifest.json");
const SCRIPT: &str = include_str!("helper/background.js");

/// How long a connection has for each part of what it sends.
const PATIENCE: Duration = Duration::from_secs(10);
const LONGEST_HEAD: u64 = 16 * 1024;
const LARGEST_BODY: usize = 64 << 20;

/// A cookie as `chrome.cookies` describes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Received {
    name: String,
    value: String,
    domain: String,
    #[serde(default)]
    host_only: bool,
    path: String,
    #[serde(default)]
    secure: bool,
    #[serde(default)]
    http_only: bool,
    #[serde(default)]
    same_site: String,
    /// In seconds since 1970. None is until the browser closes.
    expiration_date: Option<f64>,
}

/// Cookies that the other browser has handed over. It cannot be printed on purpose.
pub struct Cookies(Vec<Received>);

/// Waits for the other browser. Dropping it ends that, and removes the extension's folder.
pub struct Handover {
    /// Where the extension is.
    pub folder: PathBuf,
    receiver: Receiver<Cookies>,
    address: SocketAddr,
    is_over: Arc<AtomicBool>,
}

impl Handover {
    /// Writes the extension into a folder in `parent` and starts to listen.
    pub fn start(parent: &Path, waker: Arc<dyn EventLoopWaker>) -> Result<Self, String> {
        let mut secret = [0_u8; 32];
        getrandom::fill(&mut secret).map_err(|error| error.to_string())?;
        let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;

        let folder = folder(parent);
        remove(parent);
        let script = SCRIPT.replace("ADDRESS", &format!("http://{address}/{secret}"));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        // On Windows it is in the user's own folder, which others cannot read anyway.
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        std::fs::create_dir_all(parent)
            .and_then(|()| builder.create(&folder))
            .and_then(|()| std::fs::write(folder.join("manifest.json"), MANIFEST))
            .and_then(|()| std::fs::write(folder.join("background.js"), script))
            .map_err(|error| format!("could not write {}: {error}", folder.display()))?;

        let (sender, receiver) = channel();
        let is_over = Arc::new(AtomicBool::new(false));
        let handover = Self {
            folder,
            receiver,
            address,
            is_over: is_over.clone(),
        };
        thread::Builder::new()
            .name("sign-ins".into())
            .spawn(move || listen(&listener, &secret, &sender, &is_over, &*waker))
            .map_err(|error| error.to_string())?;
        Ok(handover)
    }

    /// The cookies, once they have come.
    pub fn take(&self) -> Option<Cookies> {
        self.receiver.try_recv().ok()
    }
}

impl Drop for Handover {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::Relaxed);
        // Wakes the thread, which then sees that it is over.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn folder(parent: &Path) -> PathBuf {
    parent.join("sign-in-helper")
}

/// Removes what a browser that did not close properly has left.
pub fn remove(parent: &Path) {
    let _ = std::fs::remove_dir_all(folder(parent));
}

fn listen(
    listener: &TcpListener,
    secret: &str,
    sender: &Sender<Cookies>,
    is_over: &AtomicBool,
    waker: &dyn EventLoopWaker,
) {
    for stream in listener.incoming() {
        if is_over.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut stream) = stream else { continue };
        let received = receive(&stream, secret);
        let status = match &received {
            Some(_) => "200 OK",
            None => "403 Forbidden",
        };
        let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(answer.as_bytes());
        if let Some(cookies) = received {
            let _ = sender.send(cookies);
            waker.wake();
            // The secret works only once.
            return;
        }
    }
}

/// Reads one request. None if it is not from the extension.
fn receive(stream: &TcpStream, secret: &str) -> Option<Cookies> {
    stream.set_read_timeout(Some(PATIENCE)).ok()?;
    stream.set_write_timeout(Some(PATIENCE)).ok()?;
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    let mut lines = (&mut reader).take(LONGEST_HEAD);
    loop {
        let mut line = String::new();
        lines.read_line(&mut line).ok()?;
        let line = line.strip_suffix("\r\n")?;
        if line.is_empty() {
            break;
        }
        head.push(line.to_owned());
    }
    if head.first()? != &format!("POST /{secret} HTTP/1.1") {
        return None;
    }
    let header = |name: &str| {
        head.iter().skip(1).find_map(|line| {
            let (found, value) = line.split_once(':')?;
            found.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    };
    // Browsers do not let a page choose this one.
    if !header("Origin")?.starts_with("chrome-extension://") {
        return None;
    }
    let length: usize = header("Content-Length")?.parse().ok()?;
    if length > LARGEST_BODY {
        return None;
    }
    let mut body = Vec::new();
    reader.take(length as u64).read_to_end(&mut body).ok()?;
    serde_json::from_slice(&body).ok().map(Cookies)
}

/// Cookies on their way into the engine.
pub struct Adding {
    left: Rc<Cell<usize>>,
    /// How many sites they are from.
    pub sites: usize,
}

impl Adding {
    pub fn is_done(&self) -> bool {
        self.left.get() == 0
    }
}

/// Gives cookies to the engine.
pub fn add(cookies: Cookies, servo: &Servo) -> Adding {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |time| time.as_secs_f64());
    let mut sites = HashSet::new();
    let cookies: Vec<_> = cookies
        .0
        .into_iter()
        .filter(|cookie| cookie.expiration_date.is_none_or(|end| end > now))
        .filter(|cookie| !is_bound(&cookie.domain))
        .filter_map(|cookie| {
            let site = reg_suffix(cookie.domain.trim_start_matches('.')).to_owned();
            let converted = convert(cookie)?;
            sites.insert(site);
            Some(converted)
        })
        .collect();
    let left = Rc::new(Cell::new(cookies.len()));
    for (url, cookie) in cookies {
        let left = left.clone();
        let done = Box::new(move || left.set(left.get() - 1));
        servo
            .site_data_manager()
            .set_cookie_for_url(url, cookie, Some(done));
    }
    Adding {
        left,
        sites: sites.len(),
    }
}

/// Whether a site ties its sign-ins to the browser they were made in (Device Bound Session
/// Credentials). A copy stops working within minutes, and could make Google end the sign-in in the
/// other browser too.
fn is_bound(domain: &str) -> bool {
    let site = reg_suffix(domain.trim_start_matches('.'));
    matches!(site.split('.').next(), Some("google" | "youtube"))
}

/// The cookie as the engine takes it, and an address that could have set it.
fn convert(received: Received) -> Option<(Url, Cookie<'static>)> {
    let host = received.domain.trim_start_matches('.');
    let scheme = if received.secure { "https" } else { "http" };
    let mut url = Url::parse(&format!("{scheme}://{host}/")).ok()?;
    url.set_path(&received.path);

    let mut cookie = Cookie::new(received.name, received.value);
    if !received.host_only {
        cookie.set_domain(host.to_owned());
    }
    cookie.set_path(received.path);
    // The engine looks for these being there, not for what they say.
    if received.secure {
        cookie.set_secure(true);
    }
    if received.http_only {
        cookie.set_http_only(true);
    }
    match received.same_site.as_str() {
        "no_restriction" => cookie.set_same_site(SameSite::None),
        "lax" => cookie.set_same_site(SameSite::Lax),
        "strict" => cookie.set_same_site(SameSite::Strict),
        _ => {}
    }
    if let Some(end) = received.expiration_date {
        cookie.set_expires(OffsetDateTime::from_unix_timestamp(end as i64).ok()?);
    }
    Some((url, cookie))
}

/// Has the engine encrypt the cookies that it keeps on disk. Call this before it starts.
pub fn protect() {
    #[cfg(windows)]
    net::saved_cookies::set_protection(net::saved_cookies::Protection {
        protect: windows::protect,
        unprotect: windows::unprotect,
    });
    // Without a key the file is as on Linux: not encrypted, and only for the user to read.
    #[cfg(target_os = "macos")]
    if keychain::has_key() {
        net::saved_cookies::set_protection(net::saved_cookies::Protection {
            protect: keychain::protect,
            unprotect: keychain::unprotect,
        });
    }
}

/// Encryption with a key in the user's keychain, which gives it only to this app.
///
/// The keychain knows an app by the certificate it is signed with. Without one, every new version
/// is another app, and the system would ask for the user's password after each update. So there is
/// no key then.
#[cfg(target_os = "macos")]
mod keychain {
    use std::sync::OnceLock;

    use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
    use sanderling::NAME;
    use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement};
    use security_framework::passwords::{get_generic_password, set_generic_password};

    const ACCOUNT: &str = "Cookies";
    /// What the keychain answers when there is no such entry.
    const NOT_FOUND: i32 = -25300;

    static KEY: OnceLock<Option<RandomizedNonceKey>> = OnceLock::new();

    pub fn has_key() -> bool {
        KEY.get_or_init(|| if is_signed() { load() } else { None })
            .is_some()
    }

    /// Whether the app is signed with a certificate from Apple.
    fn is_signed() -> bool {
        let requirement = "anchor apple generic".parse::<SecRequirement>();
        let code = SecCode::for_self(Flags::NONE);
        let (Ok(requirement), Ok(code)) = (requirement, code) else {
            return false;
        };
        code.check_validity(Flags::NONE, &requirement).is_ok()
    }

    fn load() -> Option<RandomizedNonceKey> {
        let key = match get_generic_password(NAME, ACCOUNT) {
            Ok(key) => key,
            Err(error) if error.code() == NOT_FOUND => {
                let mut key = vec![0; 32];
                getrandom::fill(&mut key).ok()?;
                set_generic_password(NAME, ACCOUNT, &key).ok()?;
                key
            }
            // The user may have refused. A new key would make the old cookies useless.
            Err(_) => return None,
        };
        RandomizedNonceKey::new(&AES_256_GCM, &key).ok()
    }

    /// The number that is used once comes first.
    pub fn protect(bytes: &[u8]) -> Option<Vec<u8>> {
        seal(KEY.get()?.as_ref()?, bytes)
    }

    pub fn unprotect(bytes: &[u8]) -> Option<Vec<u8>> {
        open(KEY.get()?.as_ref()?, bytes)
    }

    fn seal(key: &RandomizedNonceKey, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut sealed = bytes.to_vec();
        let nonce = key
            .seal_in_place_append_tag(Aad::empty(), &mut sealed)
            .ok()?;
        Some([nonce.as_ref().as_slice(), &sealed].concat())
    }

    fn open(key: &RandomizedNonceKey, bytes: &[u8]) -> Option<Vec<u8>> {
        let (nonce, sealed) = bytes.split_first_chunk::<NONCE_LEN>()?;
        let mut sealed = sealed.to_vec();
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let opened = key.open_in_place(nonce, Aad::empty(), &mut sealed).ok()?;
        Some(opened.to_vec())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn protecting() {
            let key = RandomizedNonceKey::new(&AES_256_GCM, &[7; 32]).unwrap();
            let sealed = seal(&key, b"secret").unwrap();
            assert!(!sealed.windows(6).any(|part| part == b"secret"));
            assert_eq!(open(&key, &sealed).unwrap(), b"secret");
            assert_eq!(open(&key, b"something else that is long enough"), None);
            assert_eq!(open(&key, b"short"), None);
        }
    }
}

/// Encryption with the user's Windows account. A copy of the file is of no use elsewhere, but
/// other programs of the same user can still have it decrypted.
#[cfg(windows)]
mod windows {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    pub fn protect(bytes: &[u8]) -> Option<Vec<u8>> {
        convert(bytes, true)
    }

    pub fn unprotect(bytes: &[u8]) -> Option<Vec<u8>> {
        convert(bytes, false)
    }

    fn convert(bytes: &[u8], protect: bool) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: bytes.len().try_into().ok()?,
            pbData: bytes.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        let flags = CRYPTPROTECT_UI_FORBIDDEN;
        // SAFETY: `input` is only read, and what is in `output` is copied and then freed once.
        unsafe {
            let worked = if protect {
                CryptProtectData(&input, null(), null(), null(), null(), flags, &mut output)
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    null(),
                    null(),
                    null(),
                    flags,
                    &mut output,
                )
            };
            if worked == 0 || output.pbData.is_null() {
                return None;
            }
            let length = output.cbData as usize;
            let result = std::slice::from_raw_parts(output.pbData, length).to_vec();
            LocalFree(output.pbData.cast());
            Some(result)
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn protecting() {
            let protected = super::protect(b"secret").unwrap();
            assert!(!protected.windows(6).any(|part| part == b"secret"));
            assert_eq!(super::unprotect(&protected).unwrap(), b"secret");
            assert_eq!(super::unprotect(b"something else"), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct NoWaker;

    impl EventLoopWaker for NoWaker {
        fn clone_box(&self) -> Box<dyn EventLoopWaker> {
            Box::new(self.clone())
        }

        fn wake(&self) {}
    }

    const COOKIES: &str = r#"[{"name": "a", "value": "1", "domain": ".a.example", "hostOnly": false,
        "path": "/x", "secure": true, "httpOnly": true, "sameSite": "lax", "session": false,
        "expirationDate": 4000000000.5, "storeId": "0"}]"#;

    fn send(address: SocketAddr, path: &str, origin: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nContent-Length: {}\r\n\r\n{COOKIES}",
            COOKIES.len()
        )
        .unwrap();
        let mut answer = String::new();
        // Refused before everything is read, the connection can end with an error.
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn handing_over() {
        let parent = std::env::temp_dir().join(format!("sanderling-helper-{}", std::process::id()));
        let handover = Handover::start(&parent, Arc::new(NoWaker)).unwrap();
        let script = std::fs::read_to_string(handover.folder.join("background.js")).unwrap();
        let start = format!("\"http://{}", handover.address);
        let path = script.split_once(&start).unwrap().1;
        let path = path.split_once('"').unwrap().0;
        assert_eq!(path.len(), 65);

        // A page that guesses the port, and one that even knows the secret.
        send(handover.address, "/", "https://a.example");
        send(handover.address, path, "https://a.example");
        assert!(handover.take().is_none());

        let answer = send(handover.address, path, "chrome-extension://abc");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!(handover.take().unwrap().0.len(), 1);
        let folder = handover.folder.clone();
        drop(handover);
        assert!(!folder.exists());
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn converting() {
        let mut cookies: Vec<Received> = serde_json::from_str(COOKIES).unwrap();
        let (url, cookie) = convert(cookies.remove(0)).unwrap();
        assert_eq!(url.as_str(), "https://a.example/x");
        assert_eq!(
            cookie.to_string(),
            "a=1; HttpOnly; SameSite=Lax; Secure; Path=/x; Domain=a.example; \
             Expires=Tue, 02 Oct 2096 07:06:40 GMT"
        );

        let own = r#"{"name": "__Host-b", "value": "2", "domain": "b.example", "hostOnly": true,
            "path": "/", "secure": true, "sameSite": "unspecified", "session": true}"#;
        let (url, cookie) = convert(serde_json::from_str(own).unwrap()).unwrap();
        assert_eq!(url.as_str(), "https://b.example/");
        assert_eq!(cookie.to_string(), "__Host-b=2; Secure; Path=/");
    }

    #[test]
    fn sites_with_bound_sign_ins() {
        assert!(is_bound(".google.com"));
        assert!(is_bound("accounts.google.co.uk"));
        assert!(is_bound(".youtube.com"));
        assert!(!is_bound("google.example.com"));
        assert!(!is_bound("github.com"));
    }
}
